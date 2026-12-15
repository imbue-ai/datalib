//! WhatsApp render: which chats a pass renders, and the pages it reads
//! them in, through chat-common's renderer.

use std::collections::{BTreeSet, HashSet};
use std::path::Path;

use anyhow::{Context, Result};

use datalib_contact_schema::NormalizedContact;
use datalib_etl::blob_cas::{self, BlobCas};
use datalib_etl::doltlite_raw;
use datalib_etl::pin::Pin;
use datalib_etl::progress::Progress;
use datalib_etl_chat_common::{
    render::{ChatRenderer, RenderProfile, RenderUnit, RenderUnits},
    render_batched, ChatBlobs, NormalizedChat,
};
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::RawRange;
use datalib_etl_render::pages::{block_on, pages_of_rows, PageSize};
use datalib_schema::providers::Provider;
use datalib_sql::{sql_id, Sql};
use sqlx::SqlitePool;

use super::parse::{ChatRow, Dropped, Msgstore};

/// Bump when the rendered markdown / datalib_nodes layout changes enough
/// that we need every existing WhatsApp doc rebuilt. v6: the raw store
/// is msgstore mirrored table for table, and the render cursor of a
/// store written the old way (`wa_*` tables) names a commit nothing can
/// diff against. v7: ids are minted through `datalib_id` under
/// the configured source, every row carries its backpointer, and a message's
/// id carries its stamp in its leading bits (`datalib_id`'s v8 layout).
/// Every uuid moved, `chat_uuid` among them.
/// v11: the author span carries the author's handle as `data-handle`.
/// v12: a `+1` number without ten digits after the 1 has no handle.
/// v13: each chat carries its authors' address-book entries as contacts.
/// v14: a reaction follows the author's rule (the account's own names
///      nobody; an empty sender is the chat's person), and a reactor gets
///      their address-book account.
/// v15: a message someone else sent is to the account (`to:me`).
/// v16: a chat is one document, keyed on the chat's own uuid, rather
///      than one per month.
/// v17: WhatsApp's own account (`0@s.whatsapp.net`) is called "WhatsApp",
///      not `+0`.
/// v18: a media file is linked by its key, its path in the backup.
/// v19: everyone in the address book is a card under `People`, and a
///      chat carries no copy of who wrote in it.
/// v20: a system notice (`message_type` 7) is a system item, not an empty
///      message from the account.
/// v21: a call, a deleted message and a location draw as what they are,
///      and a type render does not know is a system line and a problem,
///      never an empty message.
/// v22: each chat's render unit is its raw key, not its document uuid.
/// v23: a location is a `geo:` link, and its message's row is placed
///      there.
pub const RENDER_VERSION: u32 = 23;

pub(crate) const SOURCE_LABEL: &str = "WhatsApp";

fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: super::ids::STAMP_PRECISION,
        provider: Provider::Whatsapp,
        source_label: SOURCE_LABEL.to_string(),
        chat_kind: crate::kinds::WHATSAPP_CHAT,
        message_kind: crate::kinds::WHATSAPP_MESSAGE,
        reaction_kind: crate::kinds::WHATSAPP_REACTION,
        chat_entity_kind: super::ids::KIND_CHAT,
        render_version: RENDER_VERSION,
        layout: datalib_etl_chat_common::Layout::Chat,
        remote_media: None,
    }
}

/// What one pass rendered, what it read, and what it had to leave out.
pub struct Rendered {
    pub rendered: usize,
    /// Chats left alone: nothing they read changed.
    pub skipped: usize,
    /// The commit the pass read.
    pub new_head: String,
    pub dropped: Vec<Dropped>,
    /// Everyone the phone's address book lists, one per handle.
    pub people: Vec<NormalizedContact>,
}

/// What a message's row and the item built from it come to: a guess at
/// a short text, not a measurement. It turns a page's byte budget into a
/// count of messages, which the index on `chat_row_id` answers without
/// reading one.
const MESSAGE_BYTES: u64 = 1024;

/// Renders the chats this pass has to, a page at a time; `None` when no
/// backup has been mirrored to render. `on_render_units` is called with
/// each page's render units before the next page is read; its first call
/// names, with no inputs, every chat the pass looked for, so the ones it
/// finds gone or empty lose their documents.
pub fn render(
    raw_dir: &Path,
    source_id: &str,
    progress: &Progress,
    range: RawRange<'_>,
    size: PageSize,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
    on_render_units: &mut dyn FnMut(&[RenderUnit]) -> Result<()>,
) -> Result<Option<Rendered>> {
    let db_path = doltlite_raw::db_path_for(raw_dir);
    if !db_path.exists() {
        return Ok(None);
    }
    // No commit means nothing has been committed to render, which is
    // emptiness rather than a reason to read the working set.
    let Some(reader) = block_on(doltlite_raw::open_reader(&db_path, range.pin))
        .with_context(|| format!("open {}", db_path.display()))?
    else {
        return Ok(None);
    };
    let cas = match block_on(blob_cas::open_cas_for_render(&db_path)) {
        Ok(cas) => cas,
        Err(e) => {
            block_on(reader.close());
            return Err(e.context(format!("open the blob store beside {}", db_path.display())));
        }
    };
    let blob_step = blob_cas::step_of_tree(raw_dir);
    let pass = Pass {
        pool: reader.pool(),
        cas: cas.as_ref(),
        source_id,
        blob_step: &blob_step,
        progress,
        range,
        size,
    };
    let rendered = pass.run(reader.pin(), on_doc_complete, on_render_units);
    // Closed, not dropped, on the error path too: the next open of this
    // store is a second connection until this one is actually gone.
    block_on(async {
        reader.close().await;
        if let Some(cas) = cas {
            cas.close().await;
        }
    });
    rendered
}

struct Pass<'a> {
    pool: &'a SqlitePool,
    cas: Option<&'a BlobCas>,
    source_id: &'a str,
    blob_step: &'a str,
    progress: &'a Progress,
    range: RawRange<'a>,
    size: PageSize,
}

impl Pass<'_> {
    fn run(
        &self,
        pin: &Pin,
        on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
        on_render_units: &mut dyn FnMut(&[RenderUnit]) -> Result<()>,
    ) -> Result<Option<Rendered>> {
        let Some(store) = block_on(Msgstore::load(self.pool))? else {
            return Ok(None);
        };
        let drops = block_on(store.drops(self.pool))?;
        // With a cursor, ask doltlite which chats changed between that
        // commit and the pinned one, and join the chats the driver found
        // stale through their declared inputs. Cold start renders every
        // chat.
        let changed = match self.range.cursor {
            Some(from) => {
                let from = Pin::at(from).context("render cursor")?;
                let started = std::time::Instant::now();
                let changed = block_on(changed_chats(self.pool, &from, pin))?;
                tracing::info!(
                    source = self.source_id,
                    scan_elapsed_ms = started.elapsed().as_millis() as u64,
                    changed_chats = changed.live.len(),
                    gone_chats = changed.gone.len(),
                    "[render] whatsapp dolt_diff scan"
                );
                Some(changed)
            }
            None => None,
        };
        let wanted = self.range.narrow(changed.as_ref().map(|c| &c.live));
        // Every chat named, live or gone, with no documents first: every
        // backup is a full snapshot (the mirror drops and refills), so a
        // chat the diff named that the pinned commit no longer carries is
        // one the phone deleted, and one whose messages all went builds
        // no chat. The rendered ones follow and replace that.
        let named: RenderUnits = wanted
            .iter()
            .flatten()
            .chain(changed.iter().flat_map(|c| c.gone.iter()))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|key| RenderUnit {
                key: key.clone(),
                inputs: Vec::new(),
            })
            .collect();
        on_render_units(&named)?;

        let render: Vec<&ChatRow> = store
            .chats
            .iter()
            .filter(|c| wanted.as_ref().is_none_or(|w| w.contains(&c.jid)))
            .collect();
        let counts = block_on(store.message_counts(self.pool, &render))?;
        let weights: Vec<u64> = render
            .iter()
            .map(|c| counts.get(&c.rowid).copied().unwrap_or(0))
            .collect();
        let profile = profile();
        let mut renderer = ChatRenderer::new(
            &profile,
            self.source_id,
            self.blob_step,
            render.len(),
            self.progress,
            on_doc_complete,
        );
        let projection = |_: &NormalizedChat| ATTACHMENTS_PROJECTION_SQL;
        let blobs = ChatBlobs::new(self.pool, self.cas, &projection);
        for page in pages_of_rows(&weights, MESSAGE_BYTES, self.size) {
            let chats =
                block_on(store.load_page(self.pool, self.source_id, &render[page], &drops))?;
            render_batched(&mut renderer, &chats, &blobs, self.size.bytes)?;
            on_render_units(&renderer.take_render_units())?;
        }
        Ok(Some(Rendered {
            rendered: renderer.finish().docs_rendered,
            skipped: store.chats.len() - render.len(),
            new_head: pin.commit().to_string(),
            dropped: drops.dropped,
            people: store.people(self.source_id),
        }))
    }
}

/// SQL projection resolving an attachment's `ref_id` — the path of a
/// file the store holds — to its CAS entry, for the file's size and
/// type. Consumed by `BlobBundle::load_many`, a batch of a page's chats
/// at a time.
/// A row exists only for a file the scan actually saw, so a
/// half-extracted `Media/` tree simply yields no bytes.
const ATTACHMENTS_PROJECTION_SQL: &str = "
    SELECT name AS ref_id, blake3,
           NULL AS content_type,
           name AS upstream_name
      FROM wa_media_files INDEXED BY wa_media_files_by_name
     WHERE name IN (SELECT value FROM json_each(?)) AND blake3 IS NOT NULL";

/// What changed between two commits, as chat JIDs: the ones HEAD still
/// carries (re-render) and the ones it does not (gone upstream).
#[derive(Debug, Default)]
struct ChangedChats {
    live: HashSet<String>,
    gone: Vec<String>,
}

/// The tables whose rows carry a `chat_row_id`, and the ones that reach
/// a chat through a `message` or `message_add_on` rowid. Every mirrored
/// table is a rowid graph, so "which chat did this row belong to" is a
/// walk up that graph — at HEAD for a row that still exists, at the
/// previous commit for one that was removed.
const CHAT_ROWID_TABLES: &[&str] = &["message", "message_add_on"];
const MESSAGE_ROWID_TABLES: &[&str] = &["message_text", "message_media"];
/// Ones a backup from an older WhatsApp may not have; a table the pinned
/// commit lacks has no rows to have changed.
const OPTIONAL_MESSAGE_ROWID_TABLES: &[&str] = &["message_location", "message_call_log"];

async fn changed_chats(pool: &sqlx::SqlitePool, from: &Pin, to: &Pin) -> Result<ChangedChats> {
    let mut chat_rowids: HashSet<i64> = HashSet::new();

    chat_rowids.extend(diff_column::<i64>(pool, "chat", "_id", from, to).await?);
    for table in CHAT_ROWID_TABLES {
        chat_rowids.extend(diff_column::<i64>(pool, table, "chat_row_id", from, to).await?);
    }
    // A chat's JID is its identity: a `jid` row that changed renames the
    // render unit, so the chats on it are named on both sides — the old JID
    // reads as gone, the new one as live.
    let jid_rowids = diff_column::<i64>(pool, "jid", "_id", from, to).await?;
    for pin in [to, from] {
        chat_rowids.extend(in_list::<i64, i64>(pool, CHAT_BY_JID_SQL, &jid_rowids, pin).await?);
    }

    let mut message_rowids: HashSet<i64> = HashSet::new();
    for table in MESSAGE_ROWID_TABLES {
        message_rowids.extend(diff_column::<i64>(pool, table, "message_row_id", from, to).await?);
    }
    for table in OPTIONAL_MESSAGE_ROWID_TABLES {
        if datalib_etl::doltlite_raw::table_exists(pool, table).await? {
            message_rowids
                .extend(diff_column::<i64>(pool, table, "message_row_id", from, to).await?);
        }
    }
    // A call's row is rewritten when the call ends; its message is the one
    // `message_call_log` points at.
    if datalib_etl::doltlite_raw::table_exists(pool, "call_log").await?
        && datalib_etl::doltlite_raw::table_exists(pool, "message_call_log").await?
    {
        let calls = diff_column::<i64>(pool, "call_log", "_id", from, to).await?;
        for pin in [to, from] {
            message_rowids
                .extend(in_list::<i64, i64>(pool, MESSAGE_BY_CALL_SQL, &calls, pin).await?);
        }
    }
    // A media file arriving after its message (a `Media/` tree copied on a
    // later run) changes only the registry; find its messages by path.
    let paths = diff_column::<String>(pool, "wa_media_files", "name", from, to).await?;
    for pin in [to, from] {
        message_rowids
            .extend(in_list::<String, i64>(pool, MESSAGE_BY_PATH_SQL, &paths, pin).await?);
    }
    let addon_rowids = diff_column::<i64>(
        pool,
        "message_add_on_reaction",
        "message_add_on_row_id",
        from,
        to,
    )
    .await?;
    // Rows that still exist resolve at `to`; rows the diff removed only
    // resolve at `from`. A rowid is the same row at either.
    for pin in [to, from] {
        chat_rowids.extend(in_list::<i64, i64>(pool, CHAT_BY_ADDON_SQL, &addon_rowids, pin).await?);
    }
    let message_rowids: Vec<i64> = message_rowids.into_iter().collect();
    for pin in [to, from] {
        chat_rowids
            .extend(in_list::<i64, i64>(pool, CHAT_BY_MESSAGE_SQL, &message_rowids, pin).await?);
    }

    // A chat HEAD still names is live; one only the previous commit can
    // name is gone.
    let rowids: Vec<i64> = chat_rowids.into_iter().collect();
    let live: HashSet<String> = in_list::<i64, String>(pool, JID_BY_CHAT_SQL, &rowids, to)
        .await?
        .into_iter()
        .collect();
    let mut gone: Vec<String> = in_list::<i64, String>(pool, JID_BY_CHAT_SQL, &rowids, from)
        .await?
        .into_iter()
        .filter(|jid| !live.contains(jid))
        .collect();
    gone.sort();
    gone.dedup();
    Ok(ChangedChats { live, gone })
}

const MESSAGE_BY_PATH_SQL: &str =
    "SELECT message_row_id FROM dolt_at_message_media('{pin}') WHERE file_path IN (SELECT value FROM json_each(?))";
const MESSAGE_BY_CALL_SQL: &str = "SELECT message_row_id FROM dolt_at_message_call_log('{pin}') \
     WHERE call_log_row_id IN (SELECT value FROM json_each(?))";
const CHAT_BY_ADDON_SQL: &str =
    "SELECT chat_row_id FROM dolt_at_message_add_on('{pin}') WHERE _id IN (SELECT value FROM json_each(?))";
const CHAT_BY_MESSAGE_SQL: &str =
    "SELECT chat_row_id FROM dolt_at_message('{pin}') WHERE _id IN (SELECT value FROM json_each(?))";
const CHAT_BY_JID_SQL: &str =
    "SELECT _id FROM dolt_at_chat('{pin}') WHERE jid_row_id IN (SELECT value FROM json_each(?))";
const JID_BY_CHAT_SQL: &str = "SELECT coalesce(j.raw_string, j.user || '@' || j.server) \
     FROM dolt_at_chat('{pin}') c JOIN dolt_at_jid('{pin}') j ON j._id = c.jid_row_id \
     WHERE c._id IN (SELECT value FROM json_each(?))";

/// The `column` of every row `table` gained, lost or changed between the
/// two commits — from whichever side of the diff carries it.
async fn diff_column<T>(
    pool: &sqlx::SqlitePool,
    table: &str,
    column: &str,
    from: &Pin,
    to: &Pin,
) -> Result<Vec<T>>
where
    T: for<'r> sqlx::Decode<'r, sqlx::Sqlite> + sqlx::Type<sqlx::Sqlite> + Send + Unpin,
{
    // Audited: `table` and `column` are `&'static str` at every callsite;
    // the commit hashes are bound.
    let sql = Sql::dynamic(
        sql_id!("whatsapp_render.list_changed_column_between_commits"),
        format!(
            "SELECT coalesce(to_{column}, from_{column}) FROM dolt_diff_{table} \
         WHERE from_ref = ? AND to_ref = ? AND diff_type != 'unchanged' \
           AND coalesce(to_{column}, from_{column}) IS NOT NULL"
        ),
    );
    sql.query_scalar::<T>()
        .bind(from.commit().to_string())
        .bind(to.commit().to_string())
        .fetch_all(pool)
        .await
        .with_context(|| format!("dolt_diff_{table}"))
}

/// Run `template` (hole: `{pin}`) against the tables as they were at
/// `pin`, binding `ids` as one JSON array.
async fn in_list<T, R>(
    pool: &sqlx::SqlitePool,
    template: &'static str,
    ids: &[T],
    pin: &Pin,
) -> Result<Vec<R>>
where
    T: serde::Serialize,
    R: for<'r> sqlx::Decode<'r, sqlx::Sqlite> + sqlx::Type<sqlx::Sqlite> + Send + Unpin,
{
    // Audited: `template` is one of the `&'static str` consts above, `pin`
    // is a validated 40-hex commit hash (`Pin::at`), and the ids are bound.
    Sql::dynamic(
        sql_id!("whatsapp_render.resolve_rowids_at_commit"),
        template.replace("{pin}", pin.commit()),
    )
    .query_scalar::<R>()
    .bind(serde_json::to_string(ids)?)
    .fetch_all(pool)
    .await
    .with_context(|| format!("resolve rowids at {}", pin.commit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl::doltlite_raw::{commit_run, has_dolt_extensions, open_migrating};
    use datalib_etl_chat_common::{NormalizedChat, SharedPlace};

    /// The raw store as the download opens it, its ladder climbed.
    async fn open_doltlite(
        db_path: &std::path::Path,
        ddl: &[&str],
    ) -> anyhow::Result<sqlx::SqlitePool> {
        let pool = open_migrating(db_path, ddl, datalib_etl_whatsapp::schema_raw::LADDER).await?;
        // The mirror makes these as it fills msgstore's tables; here the
        // DDL made the tables.
        for index in datalib_etl_whatsapp::schema_raw::MSGSTORE_INDEXES {
            if doltlite_raw::table_exists(&pool, index.table).await? {
                Sql::dynamic(test_sql_id!(), index.create_sql())
                    .query()
                    .execute(&pool)
                    .await?;
            }
        }
        Ok(pool)
    }
    use sqlx::sqlite::SqlitePool;

    use datalib_sql::{test_sql, test_sql_id};

    /// The slice of msgstore's schema render reads, as the mirror engine
    /// would lay it down (rowid keys, rowid foreign keys), and the tables
    /// the provider keeps beside it.
    fn msgstore_ddl() -> Vec<String> {
        MSGSTORE_TABLES
            .iter()
            .map(|ddl| ddl.to_string())
            .chain(datalib_etl_whatsapp::schema_raw::full_ddl())
            .collect()
    }

    fn as_strs(ddl: &[String]) -> Vec<&str> {
        ddl.iter().map(String::as_str).collect()
    }

    const MSGSTORE_TABLES: &[&str] = &[
        "CREATE TABLE IF NOT EXISTS jid (_id INTEGER PRIMARY KEY, user TEXT, server TEXT, raw_string TEXT)",
        "CREATE TABLE IF NOT EXISTS chat (_id INTEGER PRIMARY KEY, jid_row_id INTEGER, subject TEXT, group_type INTEGER)",
        "CREATE TABLE IF NOT EXISTS message (_id INTEGER PRIMARY KEY, chat_row_id INTEGER, key_id TEXT, \
            from_me INTEGER, sender_jid_row_id INTEGER, timestamp INTEGER, message_type INTEGER, \
            text_data TEXT, sort_id INTEGER)",
        "CREATE TABLE IF NOT EXISTS message_media (message_row_id INTEGER PRIMARY KEY, file_path TEXT, \
            mime_type TEXT, file_size INTEGER, media_caption TEXT, media_name TEXT)",
        "CREATE TABLE IF NOT EXISTS message_add_on (_id INTEGER PRIMARY KEY, chat_row_id INTEGER, key_id TEXT, \
            from_me INTEGER, sender_jid_row_id INTEGER, parent_message_row_id INTEGER, timestamp INTEGER)",
        "CREATE TABLE IF NOT EXISTS message_add_on_reaction (message_add_on_row_id INTEGER PRIMARY KEY, reaction TEXT)",
        "CREATE TABLE IF NOT EXISTS message_text (message_row_id INTEGER PRIMARY KEY, description TEXT)",
        "CREATE TABLE IF NOT EXISTS message_location (message_row_id INTEGER PRIMARY KEY, \
            chat_row_id INTEGER, latitude REAL, longitude REAL, place_name TEXT, place_address TEXT, \
            url TEXT, live_location_final_latitude REAL, live_location_final_longitude REAL)",
        "CREATE TABLE IF NOT EXISTS call_log (_id INTEGER PRIMARY KEY, jid_row_id INTEGER, \
            from_me INTEGER, timestamp INTEGER, video_call INTEGER, duration INTEGER, \
            call_result INTEGER, group_jid_row_id INTEGER NOT NULL DEFAULT 0)",
        "CREATE TABLE IF NOT EXISTS message_call_log (message_row_id INTEGER PRIMARY KEY, \
            call_log_row_id INTEGER NOT NULL UNIQUE)",
    ];

    /// A store whose sidecar tables were committed before any backup was
    /// mirrored into it (the prepare pass does this) renders nothing,
    /// rather than failing with "no such table: jid".
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_store_no_backup_was_mirrored_into_renders_nothing() {
        let td = tempfile::tempdir().expect("tempdir");
        let raw_dir = td.path().join("raw");
        std::fs::create_dir_all(&raw_dir).expect("mkdir raw");
        let db_path = datalib_etl::doltlite_raw::db_path_for(&raw_dir);
        let pool = open_doltlite(
            &db_path,
            &as_strs(&datalib_etl_whatsapp::schema_raw::full_ddl()),
        )
        .await
        .expect("open doltlite");
        assert!(
            has_dolt_extensions(&pool).await,
            "this build links doltlite"
        );
        for q in [
            test_sql!("SELECT dolt_config('user.name', 'datalib-test')"),
            test_sql!("SELECT dolt_config('user.email', 'test@datalib.local')"),
        ] {
            q.query().execute(&pool).await.expect("dolt_config");
        }
        // Opening commits the sidecar tables already; this is a no-op
        // unless that ever stops being so.
        commit_run(&pool, "schema: apply DDL")
            .await
            .expect("commit_run");
        pool.close().await;

        let (docs, _, _) = render_capture(&raw_dir, None).await;
        assert!(docs.is_empty(), "{docs:?}");
    }

    /// Full incremental-render loop end-to-end:
    ///   1. populate a fresh raw doltlite db with two chats, commit
    ///   2. render → expect both chats rendered, cursor written
    ///   3. render again with no DB changes → expect zero rendered (the
    ///      dolt_diff filter sees an empty changed set)
    ///   4. modify a message in chat A, commit
    ///   5. render → expect only chat A's render unit(s) re-rendered
    ///   6. delete chat B outright, commit
    ///   7. render → nothing re-rendered, chat B reported gone
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dolt_diff_drives_incremental_render() {
        let td = tempfile::tempdir().expect("tempdir");
        let raw_dir = td.path().join("raw");
        std::fs::create_dir_all(&raw_dir).expect("mkdir raw");
        let db_path = datalib_etl::doltlite_raw::db_path_for(&raw_dir);

        let pool = open_doltlite(&db_path, &as_strs(&msgstore_ddl()))
            .await
            .expect("open doltlite");
        assert!(
            has_dolt_extensions(&pool).await,
            "this build links doltlite"
        );

        // dolt_commit wants a committer identity.
        for q in [
            test_sql!("SELECT dolt_config('user.name', 'datalib-test')"),
            test_sql!("SELECT dolt_config('user.email', 'test@datalib.local')"),
        ] {
            q.query().execute(&pool).await.expect("dolt_config");
        }

        // Two chats, one message each.
        seed_chat(&pool, 1, "alice@s.whatsapp.net", "k_a1", "hi from alice").await;
        seed_chat(&pool, 2, "bob@s.whatsapp.net", "k_b1", "hi from bob").await;
        let _hash1 = commit_run(&pool, "seed two chats")
            .await
            .expect("commit_run")
            .expect("doltlite returned no hash");
        pool.close().await;

        // First render — cold start (no cursor). Both chats should
        // render, and the render hands back the commit it consumed.
        let (docs1, _, first_cursor) = render_capture(&raw_dir, None).await;
        assert_eq!(
            docs1.len(),
            2,
            "first render should emit one doc per chat, got {docs1:?}"
        );
        let first_cursor = first_cursor.expect("first render pins the commit it consumed");

        // Second render — no DB changes since first cursor. dolt_diff
        // should report zero changed chats → zero docs rendered.
        let (docs2, _, _) = render_capture(&raw_dir, Some(&first_cursor)).await;
        assert!(
            docs2.is_empty(),
            "no-op rerun should render zero docs, got {docs2:?}"
        );

        // Modify alice's message and commit.
        let pool = open_doltlite(&db_path, &as_strs(&msgstore_ddl()))
            .await
            .expect("reopen doltlite");
        test_sql!("UPDATE message SET text_data = ? WHERE chat_row_id = 1")
            .query()
            .bind("hi from alice (edited)")
            .execute(&pool)
            .await
            .expect("update alice message");
        let _hash2 = commit_run(&pool, "modify alice")
            .await
            .expect("commit_run")
            .expect("doltlite returned no hash on modify");
        pool.close().await;

        // Third render — only alice's chat should be in the changed set.
        let (docs3, gone3, third_cursor) = render_capture(&raw_dir, Some(&first_cursor)).await;
        assert_eq!(
            docs3.len(),
            1,
            "after modifying one chat, render should emit exactly one doc, got {docs3:?}"
        );
        assert!(gone3.is_empty(), "nothing was deleted, got {gone3:?}");
        let expected = super::super::ids::chat("test", "alice@s.whatsapp.net").uuid;
        assert_eq!(
            docs3[0], expected,
            "rendered doc should belong to alice's chat"
        );

        // Cursor advanced past the previous HEAD.
        let third_cursor = third_cursor.expect("cursor populated 3");
        assert_ne!(
            third_cursor, first_cursor,
            "cursor should advance after a committed change"
        );

        // Delete bob's chat the way a backup does: the rows are simply not
        // there any more. The only trace is on the `from` side of the diff,
        // where the rowid still resolves to a JID.
        let pool = open_doltlite(&db_path, &as_strs(&msgstore_ddl()))
            .await
            .expect("reopen doltlite");
        for q in [
            test_sql!("DELETE FROM message WHERE chat_row_id = 2"),
            test_sql!("DELETE FROM chat WHERE _id = 2"),
            test_sql!("DELETE FROM jid WHERE _id = 2"),
        ] {
            q.query().execute(&pool).await.expect("delete bob");
        }
        commit_run(&pool, "delete bob")
            .await
            .expect("commit_run")
            .expect("doltlite returned no hash on delete");
        pool.close().await;

        let (docs4, gone4, _) = render_capture(&raw_dir, Some(&third_cursor)).await;
        assert!(
            docs4.is_empty(),
            "a deletion re-renders nothing, got {docs4:?}"
        );
        assert_eq!(gone4, vec!["bob@s.whatsapp.net".to_string()]);
    }

    /// A store no download has filled — opened by the prepare pass, or by
    /// an ingest that then failed for want of its key — renders nothing
    /// rather than failing on a msgstore table it lacks (#1251).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_store_no_download_filled_renders_nothing() {
        let td = tempfile::tempdir().expect("tempdir");
        let raw_dir = td.path().join("raw");
        std::fs::create_dir_all(&raw_dir).expect("mkdir raw");
        datalib_etl_whatsapp::processor::migrate(&raw_dir)
            .await
            .expect("migrate");

        let (docs, gone, cursor) = render_capture(&raw_dir, None).await;
        assert!(docs.is_empty(), "rendered {docs:?}");
        assert!(gone.is_empty(), "reported gone {gone:?}");
        assert_eq!(
            cursor, None,
            "a pass that read no msgstore consumes no commit"
        );

        // The first mirror that succeeds lands in that same store.
        let db_path = datalib_etl::doltlite_raw::db_path_for(&raw_dir);
        let pool = open_doltlite(&db_path, &as_strs(&msgstore_ddl()))
            .await
            .expect("open");
        assert!(
            has_dolt_extensions(&pool).await,
            "this build links doltlite"
        );
        for q in [
            test_sql!("SELECT dolt_config('user.name', 'datalib-test')"),
            test_sql!("SELECT dolt_config('user.email', 'test@datalib.local')"),
        ] {
            q.query().execute(&pool).await.expect("dolt_config");
        }
        seed_chat(&pool, 1, "alice@s.whatsapp.net", "k_a1", "hi from alice").await;
        commit_run(&pool, "first mirror").await.expect("commit_run");
        pool.close().await;
        let (docs, _, _) = render_capture(&raw_dir, cursor.as_deref()).await;
        assert_eq!(docs.len(), 1, "rendered {docs:?}");
    }

    /// Rows parse cannot place in a chat were dropped with a log line
    /// only, and an attachment missing from the backup was a count in
    /// the log; each is now something the problems sink can carry. The
    /// rows beside them that do place, and an attachment the backup
    /// holds, say nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rows_parse_drops_and_media_it_lacks_are_reported() {
        use datalib_schema::problems::Reason;

        let td = tempfile::tempdir().expect("tempdir");
        let raw_dir = td.path().join("raw");
        std::fs::create_dir_all(&raw_dir).expect("mkdir raw");
        let db_path = datalib_etl::doltlite_raw::db_path_for(&raw_dir);
        let pool = open_doltlite(&db_path, &as_strs(&msgstore_ddl()))
            .await
            .expect("open doltlite");
        assert!(
            has_dolt_extensions(&pool).await,
            "this build links doltlite"
        );
        for q in [
            test_sql!("SELECT dolt_config('user.name', 'datalib-test')"),
            test_sql!("SELECT dolt_config('user.email', 'test@datalib.local')"),
        ] {
            q.query().execute(&pool).await.expect("dolt_config");
        }
        seed_chat(&pool, 1, "picard@s.whatsapp.net", "k_p1", "Engage.").await;
        for q in [
            // A chat whose jid row is gone.
            test_sql!("INSERT INTO chat (_id, jid_row_id, subject) VALUES (2, 77, 'Ten Forward')"),
            // A message in no chat, a second with message 1's natural
            // key, and the msgstore seed row, which is no message.
            test_sql!(
                "INSERT INTO message (_id, chat_row_id, key_id, from_me, timestamp, message_type, \
                text_data, sort_id) VALUES \
                (2, 99, 'k_lost', 0, 1700000000000, 0, 'Red alert.', 1), \
                (3, 1, 'k_p1', 0, 1700000001000, 0, 'Engage, again.', 2), \
                (4, -1, '-1', 0, NULL, 0, NULL, 0), \
                (5, 1, 'k_p2', 0, 1700000004000, 1, NULL, 3)"
            ),
            // Message 1's photo is not in the backup; message 5's is.
            test_sql!(
                "INSERT INTO message_media (message_row_id, file_path, mime_type) VALUES \
                (1, 'Media/WhatsApp Images/IMG-ENTERPRISE.jpg', 'image/jpeg'), \
                (5, 'Media/WhatsApp Images/IMG-STARGAZER.jpg', 'image/jpeg')"
            ),
            test_sql!(
                "INSERT INTO wa_media_files (id, owner_id, name, blake3) VALUES \
                ('Media/WhatsApp Images#Media/WhatsApp Images/IMG-STARGAZER.jpg', \
                 'Media/WhatsApp Images', 'Media/WhatsApp Images/IMG-STARGAZER.jpg', \
                 '5ea85bd0fc9b4b9c5ef4d8a1a7c2e3f405b6c7d8e9fa0b1c2d3e4f5a6b7c8d9e')"
            ),
            // A reaction in no chat, one whose message is gone, and one
            // that lands.
            test_sql!(
                "INSERT INTO message_add_on (_id, chat_row_id, key_id, from_me, \
                parent_message_row_id, timestamp) VALUES \
                (1, 99, 'r1', 0, 1, 1700000002000), (2, 1, 'r2', 0, 42, 1700000003000), \
                (3, 1, 'r3', 1, 1, 1700000005000)"
            ),
            test_sql!(
                "INSERT INTO message_add_on_reaction (message_add_on_row_id, reaction) VALUES \
                (1, '🖖'), (2, '🖖'), (3, '🖖')"
            ),
        ] {
            q.query().execute(&pool).await.expect("seed");
        }
        commit_run(&pool, "seed").await.expect("commit_run");
        pool.close().await;

        let parsed = parsed(&raw_dir).await;

        let mut dropped: Vec<String> = parsed.dropped.iter().map(Dropped::entity_id).collect();
        dropped.sort();
        assert_eq!(
            dropped,
            [
                "chat:2",
                "message:2",
                "message:3",
                "message_add_on:1",
                "message_add_on:2"
            ]
        );
        assert!(parsed
            .dropped
            .iter()
            .all(|d| d.problem.reason == Reason::NoIdentity));
        assert_eq!(parsed.chats.len(), 1, "only the chat with a jid renders");
        let items: Vec<_> = parsed.chats[0].render_units[0].items.iter().collect();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].problems.len(), 1, "{:?}", items[0].problems);
        assert_eq!(items[0].problems[0].reason, Reason::FetchFailed);
        assert!(items[0].problems[0].sample.contains("IMG-ENTERPRISE.jpg"));
        assert_eq!(items[0].reactions.len(), 1, "the reaction that lands");
        assert!(items[1].problems.is_empty(), "{:?}", items[1].problems);
        assert!(items[1].attachments[0].ref_id.is_some());
        // Each file is named by its path's key, held or not.
        let key = |file: &str| {
            let path = format!("Media/WhatsApp Images/{file}");
            Some(("wa_media_files", path))
        };
        let key_of = |a: &datalib_etl_chat_common::types::NormalizedAttachment| {
            a.key.as_ref().map(|k| (k.edge, k.file.clone()))
        };
        assert_eq!(key_of(&items[0].attachments[0]), key("IMG-ENTERPRISE.jpg"));
        assert_eq!(key_of(&items[1].attachments[0]), key("IMG-STARGAZER.jpg"));
    }

    /// WhatsApp writes a system notice ("messages are end-to-end
    /// encrypted", "you added …") as `message_type` 7, its text usually
    /// empty. Parse read 7 as text, so each drew as an empty message from
    /// Me; and a notice left behind by a deleted chat was an error that
    /// counted on the Manage screen, though nothing was in it to lose.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_system_notice_is_a_system_item_and_one_without_its_chat_is_no_error() {
        use datalib_etl_chat_common::ItemKind;
        use datalib_schema::problems::{Reason, Severity};

        let td = tempfile::tempdir().expect("tempdir");
        let raw_dir = td.path().join("raw");
        std::fs::create_dir_all(&raw_dir).expect("mkdir raw");
        let db_path = datalib_etl::doltlite_raw::db_path_for(&raw_dir);
        let pool = open_doltlite(&db_path, &as_strs(&msgstore_ddl()))
            .await
            .expect("open doltlite");
        for q in [
            test_sql!("SELECT dolt_config('user.name', 'datalib-test')"),
            test_sql!("SELECT dolt_config('user.email', 'test@datalib.local')"),
        ] {
            q.query().execute(&pool).await.expect("dolt_config");
        }
        seed_chat(&pool, 1, "picard@s.whatsapp.net", "k_p1", "Engage.").await;
        test_sql!(
            "INSERT INTO message (_id, chat_row_id, key_id, from_me, timestamp, message_type, \
            text_data, sort_id) VALUES \
            (2, 1, 'k_notice', 1, 1700000001000, 7, NULL, 2), \
            (3, 1, 'k_named', 1, 1700000002000, 7, 'Ten Forward', 3), \
            (4, 99, 'k_left', 1, 1700000003000, 7, NULL, 1), \
            (5, 99, 'k_lost', 0, 1700000004000, 0, 'Red alert.', 2)"
        )
        .query()
        .execute(&pool)
        .await
        .expect("seed");
        commit_run(&pool, "seed").await.expect("commit_run");
        pool.close().await;

        let parsed = parsed(&raw_dir).await;

        use datalib_etl_render::blocks::typed;
        let kinds: Vec<_> = parsed.chats[0].render_units[0]
            .items
            .iter()
            .map(|i| (i.text.clone(), i.kind))
            .collect();
        assert_eq!(
            kinds,
            [
                (typed("Engage."), ItemKind::Text),
                (Vec::new(), ItemKind::System),
                (typed("Ten Forward"), ItemKind::System),
            ]
        );
        let dropped: Vec<(String, Reason, Option<Severity>)> = parsed
            .dropped
            .iter()
            .map(|d| (d.entity_id(), d.problem.reason, d.problem.severity))
            .collect();
        assert_eq!(
            dropped,
            [
                (
                    "message:4".to_string(),
                    Reason::DeliberateLoss,
                    Some(Severity::Info)
                ),
                ("message:5".to_string(), Reason::NoIdentity, None),
            ],
            "a notice without its chat is noted; a message without one is lost"
        );
    }

    /// A call's `call_log` row is rewritten when the call ends, and a
    /// place's `message_location` row can arrive after its message; either
    /// change alone has to re-render the chat it shows in.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_changed_call_or_location_re_renders_its_chat() {
        let td = tempfile::tempdir().expect("tempdir");
        let raw_dir = td.path().join("raw");
        std::fs::create_dir_all(&raw_dir).expect("mkdir raw");
        let db_path = datalib_etl::doltlite_raw::db_path_for(&raw_dir);
        let pool = open_doltlite(&db_path, &as_strs(&msgstore_ddl()))
            .await
            .expect("open doltlite");
        for q in [
            test_sql!("SELECT dolt_config('user.name', 'datalib-test')"),
            test_sql!("SELECT dolt_config('user.email', 'test@datalib.local')"),
        ] {
            q.query().execute(&pool).await.expect("dolt_config");
        }
        seed_chat(&pool, 1, "alice@s.whatsapp.net", "k_a1", "hi from alice").await;
        seed_chat(&pool, 2, "bob@s.whatsapp.net", "k_b1", "hi from bob").await;
        test_sql!(
            "INSERT INTO message (_id, chat_row_id, key_id, from_me, timestamp, message_type, \
            text_data, sort_id) VALUES (3, 1, 'k_call', 0, 1700000001000, 90, NULL, 3), \
            (4, 2, 'k_place', 0, 1700000002000, 5, NULL, 4)"
        )
        .query()
        .execute(&pool)
        .await
        .expect("seed");
        test_sql!(
            "INSERT INTO call_log (_id, jid_row_id, from_me, video_call, duration) \
            VALUES (10, 1, 0, 0, 0)"
        )
        .query()
        .execute(&pool)
        .await
        .expect("seed call_log");
        test_sql!("INSERT INTO message_call_log (message_row_id, call_log_row_id) VALUES (3, 10)")
            .query()
            .execute(&pool)
            .await
            .expect("seed message_call_log");
        commit_run(&pool, "seed").await.expect("commit_run");
        pool.close().await;
        let (_, _, cursor) = render_capture(&raw_dir, None).await;
        let cursor = cursor.expect("a cursor");

        let pool = open_doltlite(&db_path, &as_strs(&msgstore_ddl()))
            .await
            .expect("reopen");
        test_sql!("UPDATE call_log SET duration = 61 WHERE _id = 10")
            .query()
            .execute(&pool)
            .await
            .expect("end the call");
        commit_run(&pool, "call ended").await.expect("commit_run");
        pool.close().await;
        let (docs, _, cursor) = render_capture(&raw_dir, Some(&cursor)).await;
        assert_eq!(
            docs,
            [super::super::ids::chat("test", "alice@s.whatsapp.net").uuid],
            "the call's chat alone"
        );

        let pool = open_doltlite(&db_path, &as_strs(&msgstore_ddl()))
            .await
            .expect("reopen");
        test_sql!(
            "INSERT INTO message_location (message_row_id, chat_row_id, latitude, longitude) \
            VALUES (4, 2, 37.8, -122.47)"
        )
        .query()
        .execute(&pool)
        .await
        .expect("place arrives");
        commit_run(&pool, "place").await.expect("commit_run");
        pool.close().await;
        let (docs, _, _) = render_capture(&raw_dir, cursor.as_deref()).await;
        assert_eq!(
            docs,
            [super::super::ids::chat("test", "bob@s.whatsapp.net").uuid],
            "the place's chat alone"
        );
    }

    /// Every `message_type` but text, a system notice and one with a
    /// `message_media` row read as text, so a call, a deleted message, a
    /// location or a type render does not know drew as an empty message
    /// from whoever sent it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn calls_deletions_locations_and_unknown_types_draw_as_what_they_are() {
        use datalib_etl_chat_common::ItemKind;
        use datalib_schema::problems::Reason;

        let td = tempfile::tempdir().expect("tempdir");
        let raw_dir = td.path().join("raw");
        std::fs::create_dir_all(&raw_dir).expect("mkdir raw");
        let db_path = datalib_etl::doltlite_raw::db_path_for(&raw_dir);
        let pool = open_doltlite(&db_path, &as_strs(&msgstore_ddl()))
            .await
            .expect("open doltlite");
        for q in [
            test_sql!("SELECT dolt_config('user.name', 'datalib-test')"),
            test_sql!("SELECT dolt_config('user.email', 'test@datalib.local')"),
        ] {
            q.query().execute(&pool).await.expect("dolt_config");
        }
        seed_chat(&pool, 1, "17015550101@s.whatsapp.net", "k_1", "Number One.").await;
        test_sql!(
            "INSERT INTO message (_id, chat_row_id, key_id, from_me, timestamp, message_type, \
            text_data, sort_id) VALUES \
            (2, 1, 'k_missed', 0, 1700000001000, 90, NULL, 2), \
            (3, 1, 'k_video', 1, 1700000002000, 90, NULL, 3), \
            (4, 1, 'k_gone', 0, 1700000003000, 15, NULL, 4), \
            (5, 1, 'k_mine_gone', 1, 1700000004000, 15, NULL, 5), \
            (6, 1, 'k_place', 0, 1700000005000, 5, NULL, 6), \
            (7, 1, 'k_live', 1, 1700000006000, 16, NULL, 7), \
            (8, 1, 'k_odd', 0, 1700000007000, 87, NULL, 8), \
            (9, 1, 'k_photo', 0, 1700000008000, 1, NULL, 9), \
            (10, 1, 'k_album', 0, 1700000009000, 99, NULL, 10)"
        )
        .query()
        .execute(&pool)
        .await
        .expect("seed messages");
        test_sql!(
            "INSERT INTO call_log (_id, jid_row_id, from_me, timestamp, video_call, duration, \
            call_result) VALUES (10, 1, 0, 1700000001000, 0, 0, 2), \
            (11, 1, 1, 1700000002000, 1, 252, 5)"
        )
        .query()
        .execute(&pool)
        .await
        .expect("seed call_log");
        test_sql!(
            "INSERT INTO message_call_log (message_row_id, call_log_row_id) VALUES \
            (2, 10), (3, 11)"
        )
        .query()
        .execute(&pool)
        .await
        .expect("seed message_call_log");
        test_sql!(
            "INSERT INTO message_location (message_row_id, chat_row_id, latitude, longitude, \
            place_name, place_address, live_location_final_latitude, live_location_final_longitude) \
            VALUES (6, 1, 37.8, -122.47, 'Starfleet Academy', 'Presidio, San Francisco', NULL, NULL), \
            (7, 1, 37.8, -122.47, NULL, NULL, 37.81, -122.48)"
        )
        .query()
        .execute(&pool)
        .await
        .expect("seed message_location");
        commit_run(&pool, "seed").await.expect("commit_run");
        pool.close().await;

        let parsed = parsed(&raw_dir).await;

        let items = &parsed.chats[0].render_units[0].items;
        let drawn: Vec<(ItemKind, String, Option<&str>)> = items
            .iter()
            .map(|i| {
                (
                    i.kind,
                    datalib_etl_render::blocks::draw(&i.text),
                    i.system_note.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            drawn,
            [
                (ItemKind::Text, "Number One.\n\n".to_string(), None),
                (
                    ItemKind::System,
                    String::new(),
                    Some("Missed voice call from +17015550101")
                ),
                (
                    ItemKind::System,
                    String::new(),
                    Some("Video call to +17015550101, 4:12")
                ),
                (
                    ItemKind::System,
                    String::new(),
                    Some("+17015550101 deleted a message")
                ),
                (
                    ItemKind::System,
                    String::new(),
                    Some("You deleted a message")
                ),
                (ItemKind::Text, String::new(), None),
                (ItemKind::Text, String::new(), None),
                (
                    ItemKind::System,
                    String::new(),
                    Some("A WhatsApp message of a kind Datalib cannot show yet (type 87)")
                ),
                (
                    ItemKind::Text,
                    "Photo, not in this backup\n\n".to_string(),
                    None
                ),
                (
                    ItemKind::System,
                    String::new(),
                    Some("+17015550101 sent an album")
                ),
            ]
        );
        let places: Vec<Option<SharedPlace>> = items.iter().map(|i| i.place.clone()).collect();
        let place = |name: Option<&str>, lat, lon, live| {
            Some(SharedPlace {
                name: name.map(str::to_string),
                lat,
                lon,
                live,
            })
        };
        assert_eq!(
            places[5..7],
            [
                place(
                    Some("Starfleet Academy, Presidio, San Francisco"),
                    37.8,
                    -122.47,
                    false
                ),
                place(None, 37.81, -122.48, true),
            ],
            "a live location is where its sharing ended"
        );
        let problems: Vec<(usize, Reason)> = items
            .iter()
            .enumerate()
            .flat_map(|(n, i)| i.problems.iter().map(move |p| (n, p.reason)))
            .collect();
        assert_eq!(
            problems,
            [(7, Reason::UncoveredType)],
            "only the type render cannot draw is a problem"
        );
    }

    /// A chat was one document a month, each minted from the month; a
    /// chat spanning two months is one document, keyed on the chat.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_chat_spanning_two_months_is_one_document() {
        let td = tempfile::tempdir().expect("tempdir");
        let raw_dir = td.path().join("raw");
        std::fs::create_dir_all(&raw_dir).expect("mkdir raw");
        let db_path = datalib_etl::doltlite_raw::db_path_for(&raw_dir);
        let pool = open_doltlite(&db_path, &as_strs(&msgstore_ddl()))
            .await
            .expect("open doltlite");
        assert!(
            has_dolt_extensions(&pool).await,
            "this build links doltlite"
        );
        for q in [
            test_sql!("SELECT dolt_config('user.name', 'datalib-test')"),
            test_sql!("SELECT dolt_config('user.email', 'test@datalib.local')"),
        ] {
            q.query().execute(&pool).await.expect("dolt_config");
        }
        // 2023-11-14, then 2023-12-14.
        seed_chat(&pool, 1, "picard@s.whatsapp.net", "k_nov", "Engage.").await;
        test_sql!(
            "INSERT INTO message (_id, chat_row_id, key_id, from_me, timestamp, message_type, \
                text_data, sort_id) VALUES (2, 1, 'k_dec', 1, 1702592000000, 0, 'Aye.', 2)"
        )
        .query()
        .execute(&pool)
        .await
        .expect("seed");
        commit_run(&pool, "seed").await.expect("commit_run");
        pool.close().await;

        let (docs, _, _) = render_capture(&raw_dir, None).await;
        let chat = super::super::ids::chat("test", "picard@s.whatsapp.net").uuid;
        assert_eq!(docs, [chat], "one document, the chat's own");
    }

    /// A store with Picard's chat of one message and Riker's of three,
    /// committed, and the pool still open on it.
    async fn two_chats(raw_dir: &Path) -> SqlitePool {
        let db_path = doltlite_raw::db_path_for(raw_dir);
        let pool = open_doltlite(&db_path, &as_strs(&msgstore_ddl()))
            .await
            .expect("open doltlite");
        for q in [
            test_sql!("SELECT dolt_config('user.name', 'datalib-test')"),
            test_sql!("SELECT dolt_config('user.email', 'test@datalib.local')"),
        ] {
            q.query().execute(&pool).await.expect("dolt_config");
        }
        seed_chat(&pool, 1, "picard@s.whatsapp.net", "k_p1", "Engage.").await;
        seed_chat(&pool, 2, "riker@s.whatsapp.net", "k_r1", "Aye, sir.").await;
        test_sql!(
            "INSERT INTO message (_id, chat_row_id, key_id, from_me, timestamp, message_type, \
            text_data, sort_id) VALUES \
            (3, 2, 'k_r2', 1, 1700000001000, 0, 'Shields up.', 2), \
            (4, 2, 'k_r3', 0, 1700000002000, 0, 'Red alert.', 3)"
        )
        .query()
        .execute(&pool)
        .await
        .expect("seed");
        commit_run(&pool, "seed").await.expect("commit_run");
        pool
    }

    /// A pass a change to one chat narrows reads that chat's messages
    /// and no other's, by the index on `chat_row_id`. Reading every
    /// message and then narrowing, as the render once did, reads Riker's
    /// three as well as Picard's one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_narrowed_pass_reads_only_the_messages_of_the_chats_it_renders() {
        let td = tempfile::tempdir().expect("tempdir");
        let raw_dir = td.path().join("raw");
        std::fs::create_dir_all(&raw_dir).expect("mkdir raw");
        two_chats(&raw_dir).await.close().await;
        let (docs, _, cursor) = render_capture(&raw_dir, None).await;
        assert_eq!(docs.len(), 2);
        let cursor = cursor.expect("a cursor");

        let db_path = doltlite_raw::db_path_for(&raw_dir);
        let pool = open_doltlite(&db_path, &as_strs(&msgstore_ddl()))
            .await
            .expect("reopen");
        test_sql!("UPDATE message SET text_data = 'Make it so.' WHERE _id = 1")
            .query()
            .execute(&pool)
            .await
            .expect("edit Picard's");
        commit_run(&pool, "edit").await.expect("commit_run");
        pool.close().await;

        let recording = datalib_sql_work::record_under(&raw_dir);
        let (docs, _, _) = render_capture(&raw_dir, Some(&cursor)).await;
        let ran = recording.take();
        assert_eq!(
            docs,
            [super::super::ids::chat("test", "picard@s.whatsapp.net").uuid]
        );
        let bodies_read: u64 = ran
            .iter()
            .filter(|r| r.sql.contains("text_data"))
            .map(|r| r.work.rows)
            .sum();
        assert_eq!(bodies_read, 1, "{ran:#?}");
    }

    /// Rendered a chat a page, the documents are the ones a single page
    /// renders.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_chat_a_page_renders_what_one_page_does() {
        let td = tempfile::tempdir().expect("tempdir");
        let raw_dir = td.path().join("raw");
        std::fs::create_dir_all(&raw_dir).expect("mkdir raw");
        two_chats(&raw_dir).await.close().await;
        let by_document = |docs: Vec<RenderedDocument>| {
            let mut out: Vec<(String, String)> = docs
                .into_iter()
                .map(|d| (d.document_uuid.clone(), format!("{d:?}")))
                .collect();
            out.sort();
            out
        };
        let (whole, _, _) = render_in_pages(&raw_dir, None, PageSize::DEFAULT).await;
        let one_chat = PageSize {
            render_units: 1,
            ..PageSize::DEFAULT
        };
        let (paged, _, _) = render_in_pages(&raw_dir, None, one_chat).await;
        assert_eq!(whole.len(), 2);
        assert_eq!(by_document(paged), by_document(whole));
    }

    /// One jid, chat and message, all sharing `rowid` — the shape the
    /// mirror engine lays down from a real msgstore.
    async fn seed_chat(pool: &SqlitePool, rowid: i64, chat_jid: &str, key_id: &str, text: &str) {
        test_sql!(
            "INSERT INTO jid (_id, user, server, raw_string) VALUES (?, ?, 's.whatsapp.net', ?)"
        )
        .query()
        .bind(rowid)
        .bind(chat_jid.split('@').next().unwrap())
        .bind(chat_jid)
        .execute(pool)
        .await
        .expect("insert jid");
        test_sql!("INSERT INTO chat (_id, jid_row_id, subject) VALUES (?, ?, NULL)")
            .query()
            .bind(rowid)
            .bind(rowid)
            .execute(pool)
            .await
            .expect("insert chat");
        test_sql!(
            "INSERT INTO message (_id, chat_row_id, key_id, from_me, timestamp, \
                message_type, text_data, sort_id) \
             VALUES (?, ?, ?, 0, 1700000000000, 0, ?, 1)"
        )
        .query()
        .bind(rowid)
        .bind(rowid)
        .bind(key_id)
        .bind(text)
        .execute(pool)
        .await
        .expect("insert message");
    }

    /// What a pass reads before it renders: every chat that holds a
    /// message, all on one page, and the rows it drops.
    struct Parsed {
        chats: Vec<NormalizedChat>,
        dropped: Vec<Dropped>,
    }

    async fn parsed(raw_dir: &Path) -> Parsed {
        let db_path = doltlite_raw::db_path_for(raw_dir);
        let reader = doltlite_raw::open_reader(&db_path, None)
            .await
            .expect("open the reader")
            .expect("a commit");
        let pool = reader.pool();
        let store = Msgstore::load(pool)
            .await
            .expect("load")
            .expect("a mirrored store");
        let drops = store.drops(pool).await.expect("drops");
        let page: Vec<&ChatRow> = store.chats.iter().collect();
        let chats = store
            .load_page(pool, "test", &page, &drops)
            .await
            .expect("load the page");
        reader.close().await;
        Parsed {
            chats,
            dropped: drops.dropped,
        }
    }

    /// Rendered document uuids, the chat JIDs reported gone, and the
    /// commit the render consumed.
    async fn render_capture(
        raw_dir: &Path,
        cursor: Option<&str>,
    ) -> (Vec<String>, Vec<String>, Option<String>) {
        let (docs, gone, head) = render_in_pages(raw_dir, cursor, PageSize::DEFAULT).await;
        let uuids = docs.into_iter().map(|d| d.document_uuid).collect();
        (uuids, gone, head)
    }

    async fn render_in_pages(
        raw_dir: &Path,
        cursor: Option<&str>,
        size: PageSize,
    ) -> (Vec<RenderedDocument>, Vec<String>, Option<String>) {
        let raw_dir = raw_dir.to_path_buf();
        let cursor = cursor.map(str::to_string);
        // The render is sync and blocks on the store, so it runs off the
        // test's reactor thread.
        tokio::task::spawn_blocking(move || {
            // What the driver hands a provider whose declared inputs are
            // all unchanged: the cursor, and an empty stale set.
            let stale = HashSet::new();
            let range = RawRange {
                cursor: cursor.as_deref(),
                pin: None,
                stale: Some(&stale),
            };
            let mut emitted: Vec<RenderedDocument> = Vec::new();
            let mut units: Vec<RenderUnit> = Vec::new();
            let rendered = render(
                &raw_dir,
                "test",
                &Progress::noop(),
                range,
                size,
                &mut |md| {
                    emitted.push(md);
                    Ok(())
                },
                &mut |page| {
                    units.extend_from_slice(page);
                    Ok(())
                },
            )
            .expect("render");
            let Some(rendered) = rendered else {
                return (Vec::new(), Vec::new(), None);
            };
            // A chat declared with nothing and never rendered is one the
            // run found gone, reported here as the JID it was named by.
            let rendered_keys: HashSet<&str> = units
                .iter()
                .filter(|b| !b.inputs.is_empty())
                .map(|b| b.key.as_str())
                .collect();
            let mut gone: Vec<String> = units
                .iter()
                .filter(|b| b.inputs.is_empty() && !rendered_keys.contains(b.key.as_str()))
                .map(|b| b.key.clone())
                .collect();
            gone.sort();
            gone.dedup();
            (emitted, gone, Some(rendered.new_head))
        })
        .await
        .expect("spawn_blocking joined")
    }
}
