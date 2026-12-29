//! Raw-store schema for the Google Takeout provider.

use datalib_etl::doltlite_raw::{self as dr, Migration, WirePayload, WirePayloadRow};
use datalib_etl_macros::{CasEdgeRow, WirePayloadRow};
use datalib_sql::{sql, sql_id, Sql};
use uuid::Uuid;

/// Entity tables. [`full_ddl`] gives each of these, and each of
/// [`EDGE_TABLES`], a paired `<table>_bookkeeping` sidecar.
pub const DATA_TABLES: &[&str] = &[
    "maps_reviews",
    "maps_saved_places",
    "maps_photos",
    "youtube_watch_history",
    "youtube_subscriptions",
    "chat_groups",
    "chat_users",
    "chat_messages",
    "gemini_activity",
    "maps_saved_lists",
    "my_maps_placemarks",
    "play_books_annotations",
    "export_records",
    // Google Voice feed (own `schema_raw`); see `google_voice::schema_raw`.
    "voice_messages",
    "voice_bills",
    "voice_greetings",
];

/// Per-provider CAS edge tables.
pub const EDGE_TABLES: &[&str] = &[
    "chat_attachments",
    "gemini_attachments",
    "voice_attachments",
    "maps_photo_files",
    "keep_attachments",
    "export_files",
];

/// Per-provider uuidv5 namespace constant. Recipes are kebab-ish
/// strings (`"maps_review:{ftid}:{date}"`, `"youtube:watch:{id}:{ts}"`,
/// …) hashed under this namespace; the resulting Uuid is the row's
/// `id`.
pub fn google_takeout_ns() -> Uuid {
    Uuid::new_v5(&Uuid::NAMESPACE_DNS, b"google-takeout.datalib")
}

pub fn ns_id(recipe: &str) -> String {
    Uuid::new_v5(&google_takeout_ns(), recipe.as_bytes())
        .as_hyphenated()
        .to_string()
}

// ── Maps ────────────────────────────────────────────────────────────

/// `maps_reviews` — one row per review the user wrote.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "maps_reviews")]
pub struct MapsReviewRow {
    pub id_and_payload: WirePayload,
    pub occurred_at: Option<String>,
}

/// `maps_saved_places` — one row per "saved place" (starred, wantgo,
/// list entry, etc.). PK recipe:
/// `uuidv5(NS, "maps_saved:{ftid, else cid, else q= query}:{date}")`.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "maps_saved_places")]
pub struct MapsSavedPlaceRow {
    pub id_and_payload: WirePayload,
    pub occurred_at: Option<String>,
}

/// `maps_photos` — one row per photo the user uploaded to a place. Its
/// media's bytes are a [`MapsPhotoFileRow`]'s.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "maps_photos")]
pub struct MapsPhotoRow {
    pub id_and_payload: WirePayload,
    pub occurred_at: Option<String>,
}

/// `maps_photo_files` — per-provider CAS edge for a Maps photo's media.
/// `owner_id` is the photo's row and `name` the media's name in
/// `Maps/Photos and videos/`, which is also the photo's id; a page links
/// the media by that key.
#[derive(Debug, Clone, CasEdgeRow)]
#[cas_edge_row(table = "maps_photo_files")]
pub struct MapsPhotoFileRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub blake3: Option<String>,
}

impl MapsPhotoFileRow {
    pub fn new(photo_id: &str, blake3: Option<&str>) -> Self {
        use datalib_etl::blob_cas::CasEdgeRow as _;
        Self {
            id: Self::pk_recipe(photo_id, photo_id),
            owner_id: photo_id.to_string(),
            name: photo_id.to_string(),
            blake3: blake3.map(str::to_string),
        }
    }
}

// ── YouTube ─────────────────────────────────────────────────────────

/// `youtube_watch_history` — one row per video watched.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "youtube_watch_history")]
pub struct YoutubeWatchRow {
    pub id_and_payload: WirePayload,
    pub occurred_at: Option<String>,
    pub video_id: Option<String>,
    pub channel_id: Option<String>,
}

/// `youtube_subscriptions` — one row per channel the user subscribes
/// to. PK is the upstream `Channel Id` (`UC…`). Not event-shaped; no
/// `occurred_at`.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "youtube_subscriptions")]
pub struct YoutubeSubscriptionRow {
    pub id_and_payload: WirePayload,
    pub channel_title: Option<String>,
}

/// `maps_saved_lists` — one row per place on a list under `Saved/`. A
/// list has no id upstream, and neither has its entry: the id is the
/// list's file, the entry's title and URL, and how many times that pair
/// came before it in the file.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "maps_saved_lists")]
pub struct MapsSavedListRow {
    pub id_and_payload: WirePayload,
    /// The export file it came from, which holds the whole of its list.
    pub file: String,
}

/// `my_maps_placemarks` — one row per pin, line or shape on a My Maps
/// map, from the `.kmz` under `My Maps/`. Keyed by the map's file, the
/// layer's and the placemark's name, its geometry, and the occurrence.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "my_maps_placemarks")]
pub struct MyMapsPlacemarkRow {
    pub id_and_payload: WirePayload,
    pub file: String,
}

/// `play_books_annotations` — one row per highlight, note, bookmark or
/// listening position in a book's page under `Google Play Books/`.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "play_books_annotations")]
pub struct PlayBooksAnnotationRow {
    pub id_and_payload: WirePayload,
    pub file: String,
    pub occurred_at: Option<String>,
}

// ── Google Chat ─────────────────────────────────────────────────────

/// `chat_groups` — one row per Google Chat space/DM. PK is the
/// takeout directory name (`"DM 2ZwEI8AAAAE"`, `"Space Foo"`); the
/// payload is the verbatim `group_info.json`.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "chat_groups")]
pub struct ChatGroupRow {
    pub id_and_payload: WirePayload,
}

/// `chat_users` — one row per Google Chat user surfaced under
/// `Users/User <id>/user_info.json`. PK is the directory name. The
/// payload is the verbatim `user_info.json` — render uses
/// `payload.user.email` to identify the self in DM display-name
/// derivation.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "chat_users")]
pub struct ChatUserRow {
    pub id_and_payload: WirePayload,
}

/// `chat_messages` — one row per chat message.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "chat_messages")]
pub struct ChatMessageRow {
    pub id_and_payload: WirePayload,
    pub group_id: String,
    pub sender_email: Option<String>,
    pub occurred_at: Option<String>,
}

/// `chat_attachments` — per-provider CAS edge for attachments
/// referenced by chat messages. `owner_id` is the message's row and
/// `name` `<message_id>/<export_name>` ([`Self::attachment`]):
/// the filename Takeout used to land the bytes alongside
/// `messages.json` repeats across groups, so the message makes it the
/// file's own, and a page links it by that key.
#[derive(Debug, Clone, CasEdgeRow)]
#[cas_edge_row(table = "chat_attachments")]
pub struct ChatAttachmentRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub blake3: Option<String>,
}

impl ChatAttachmentRow {
    /// The ref of the file `export_name` names as `message_id` attaches it.
    pub fn attachment(message_id: &str, export_name: &str) -> String {
        format!("{message_id}/{export_name}")
    }

    /// The row id of that edge.
    pub fn edge_id(message_id: &str, export_name: &str) -> String {
        use datalib_etl::blob_cas::CasEdgeRow as _;
        Self::pk_recipe(message_id, &Self::attachment(message_id, export_name))
    }
}

// ── Gemini Apps ─────────────────────────────────────────────────────

/// `gemini_activity` — one row per Gemini Apps conversation cell.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "gemini_activity")]
pub struct GeminiActivityRow {
    pub id_and_payload: WirePayload,
    pub occurred_at: Option<String>,
}

/// `gemini_attachments` — per-provider CAS edge for files Gemini
/// surfaced inline in a cell. `owner_id` is the cell's row and `name`
/// `<activity_id>/<filename>` ([`Self::attachment`]): the
/// sibling file the cell's anchor pointed at, whose name a later export
/// can give another file, as the activity attaches it.
#[derive(Debug, Clone, CasEdgeRow)]
#[cas_edge_row(table = "gemini_attachments")]
pub struct GeminiAttachmentRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub blake3: Option<String>,
}

impl GeminiAttachmentRow {
    /// The ref of the file `filename` names as `activity_id` attaches it.
    pub fn attachment(activity_id: &str, filename: &str) -> String {
        format!("{activity_id}/{filename}")
    }

    /// The row id of that edge.
    pub fn edge_id(activity_id: &str, filename: &str) -> String {
        use datalib_etl::blob_cas::CasEdgeRow as _;
        Self::pk_recipe(activity_id, &Self::attachment(activity_id, filename))
    }
}

// ── Products read a file at a time ──────────────────────────────────

/// `export_records` — one row per record of the products whose files
/// each hold the whole of their records and need no columns of their
/// own: a Keep note, a task list, a My Activity entry
/// ([`super::export_records::ExportFeed`] lists them).
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "export_records")]
pub struct ExportRecordRow {
    pub id_and_payload: WirePayload,
    /// An [`super::export_records::ExportFeed`].
    pub feed: String,
    pub file: String,
    pub occurred_at: Option<String>,
}

/// `keep_attachments` — per-provider CAS edge for a picture or recording
/// on a Keep note. `owner_id` is the note's row and `name` the file's
/// name in `Keep/`, as the note's `attachments[].filePath` gives it.
#[derive(Debug, Clone, CasEdgeRow)]
#[cas_edge_row(table = "keep_attachments")]
pub struct KeepAttachmentRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub blake3: Option<String>,
}

/// `export_files` — the CAS edge of each export file the other tables do
/// not hold all of ([`super::other_files`]). `name` is its path under
/// `Takeout/` and `owner_id` the folder it leaves the export with.
#[derive(Debug, Clone, CasEdgeRow)]
#[cas_edge_row(table = "export_files", owner_index = false)]
pub struct ExportFileRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub blake3: Option<String>,
}

// ── DDL composition ────────────────────────────────────────────────

/// What a read prunes by: a re-read file's rows (`per_file`), a re-read
/// group's messages (`google_chat`). Without them each file or group
/// read walks its whole table.
pub const SCOPE_INDEXES: &[(&str, &str, &str)] = &[
    ("chat_messages", "group_id", CHAT_MESSAGES_BY_GROUP),
    ("maps_saved_lists", "file", MAPS_SAVED_LISTS_BY_FILE),
    ("my_maps_placemarks", "file", MY_MAPS_PLACEMARKS_BY_FILE),
    (
        "play_books_annotations",
        "file",
        PLAY_BOOKS_ANNOTATIONS_BY_FILE,
    ),
    ("export_records", "file", EXPORT_RECORDS_BY_FILE),
    ("voice_messages", "folder", VOICE_MESSAGES_BY_FOLDER),
];

pub const CHAT_MESSAGES_BY_GROUP: &str = "chat_messages_by_group";
pub const MAPS_SAVED_LISTS_BY_FILE: &str = "maps_saved_lists_by_file";
pub const MY_MAPS_PLACEMARKS_BY_FILE: &str = "my_maps_placemarks_by_file";
pub const PLAY_BOOKS_ANNOTATIONS_BY_FILE: &str = "play_books_annotations_by_file";
pub const EXPORT_RECORDS_BY_FILE: &str = "export_records_by_file";
pub const VOICE_MESSAGES_BY_FOLDER: &str = "voice_messages_by_folder";

fn scope_index_ddl((table, column, index): &(&str, &str, &str)) -> String {
    format!("CREATE INDEX IF NOT EXISTS {index} ON {table}({column})")
}

pub fn full_ddl() -> Vec<String> {
    use datalib_etl::blob_cas::CasEdgeRow as _;
    let mut out: Vec<String> = vec![
        MapsReviewRow::ddl(),
        MapsSavedPlaceRow::ddl(),
        MapsPhotoRow::ddl(),
        YoutubeWatchRow::ddl(),
        YoutubeSubscriptionRow::ddl(),
        ChatGroupRow::ddl(),
        ChatUserRow::ddl(),
        ChatMessageRow::ddl(),
        GeminiActivityRow::ddl(),
        MapsSavedListRow::ddl(),
        MyMapsPlacemarkRow::ddl(),
        PlayBooksAnnotationRow::ddl(),
        ExportRecordRow::ddl(),
        // Shared file-cursor table; we own one or more
        // `google_takeout/<feed>` scopes inside it.
        datalib_etl_files::file_checkpoint::INGESTED_FILES_DDL.to_string(),
    ];
    out.extend(ChatAttachmentRow::all_ddl());
    out.extend(GeminiAttachmentRow::all_ddl());
    out.extend(MapsPhotoFileRow::all_ddl());
    out.extend(KeepAttachmentRow::all_ddl());
    out.extend(ExportFileRow::all_ddl());
    // Google Voice feed's own tables (entity + CAS edge DDL); the
    // bookkeeping loop below covers its `_bookkeeping` sidecars.
    out.extend(super::google_voice::schema_raw::voice_table_ddl());
    out.extend(SCOPE_INDEXES.iter().map(scope_index_ddl));
    for table in DATA_TABLES.iter().chain(EDGE_TABLES.iter()) {
        out.push(dr::bookkeeping_ddl_for(table));
    }
    out
}

/// The raw store's migration ladder (etl/README.md §"The migration
/// ladder").
pub const LADDER: &[Migration] = &[
    Migration {
        version: 1,
        name: "the Maps, YouTube history and Gemini files are read again by their fixed readers",
        apply: |conn| Box::pin(read_again(conn, REREAD_V1)),
    },
    Migration {
        version: 2,
        name: "the YouTube history, Gemini and Chat files are read again for time zones \
               outside North America",
        apply: |conn| Box::pin(read_again(conn, REREAD_V2)),
    },
    Migration {
        version: 3,
        name: "the Chat files are read again for the files of a message's earlier versions",
        apply: |conn| Box::pin(read_again(conn, REREAD_V3)),
    },
    Migration {
        version: 4,
        name: "the Voice files are read again for the calls whose names do not say what they are",
        apply: |conn| Box::pin(read_again(conn, REREAD_V4)),
    },
    Migration {
        version: 5,
        name: "the Voice files are read again: a message's, a bill's and a group's ids hash \
               with blake3",
        apply: |conn| Box::pin(read_again(conn, REREAD_V5)),
    },
    Migration {
        version: 6,
        name: "a Chat or Gemini attachment is keyed by its owner and its name, a Maps \
               photo's media by its file",
        apply: |conn| Box::pin(files_keyed(conn)),
    },
    Migration {
        version: 7,
        name: "a record's own time is occurred_at, and a Maps photo's is RFC 9557",
        apply: |conn| Box::pin(occurred_at(conn)),
    },
    Migration {
        version: 8,
        name: "the YouTube history, Gemini and Play Books files are read again: an entry's id \
               is the same in an export dated in summer time and one dated in winter time",
        apply: |conn| Box::pin(read_again(conn, REREAD_V8)),
    },
    Migration {
        version: 9,
        name: "every file but the Voice ones is read again: an entry of a web page keeps the \
               page's own HTML, and a file is said to be held in rows once compared with them",
        apply: |conn| Box::pin(read_again(conn, REREAD_V9)),
    },
];

/// Rung 7. The tables that kept a record's time as `when_ts`.
const KEPT_WHEN_TS: [&str; 8] = [
    "chat_messages",
    "gemini_activity",
    "maps_photos",
    "maps_reviews",
    "maps_saved_places",
    "play_books_annotations",
    "voice_messages",
    "youtube_watch_history",
];

/// Rung 7. A Maps photo's Unix seconds become the text
/// `maps_photos::unix_seconds_as_rfc9557` writes; anything else is kept.
const MAPS_PHOTO_TIMES: [dr::Statement; 1] = [dr::Statement {
    what: "writing each Maps photo's Unix time as RFC 9557",
    sql: "UPDATE maps_photos \
          SET occurred_at = strftime('%Y-%m-%dT%H:%M:%SZ', CAST(occurred_at AS INTEGER), 'unixepoch') \
          WHERE occurred_at <> '' AND occurred_at NOT GLOB '*[^0-9]*'",
}];

async fn occurred_at(conn: &mut sqlx::SqliteConnection) -> anyhow::Result<()> {
    for table in KEPT_WHEN_TS {
        dr::rename_columns(conn, table, &[("when_ts", "occurred_at")]).await?;
    }
    if dr::table_exists(&mut *conn, "maps_photos").await? {
        dr::run_statements(conn, &MAPS_PHOTO_TIMES).await?;
    }
    Ok(())
}

async fn files_keyed(conn: &mut sqlx::SqliteConnection) -> anyhow::Result<()> {
    attachments_keyed_by_owner(conn).await?;
    maps_photo_media_becomes_an_edge(conn).await
}

/// A Maps photo kept its media's hash on its own row, so no key named the
/// media. It moves to `maps_photo_files`, which this creates with its
/// sidecar rather than leave to the open, whose new table would make
/// every file of the export be read again.
async fn maps_photo_media_becomes_an_edge(conn: &mut sqlx::SqliteConnection) -> anyhow::Result<()> {
    use anyhow::Context as _;
    use datalib_etl::blob_cas::CasEdgeRow as _;
    use datalib_etl::bulk::BulkUpsertable as _;
    if !column_exists(conn, "maps_photos", "blake3").await? {
        return Ok(());
    }
    let mut statements = MapsPhotoFileRow::all_ddl();
    statements.push(dr::bookkeeping_ddl_for(MapsPhotoFileRow::TABLE));
    statements.push(
        "INSERT INTO maps_photo_files (id, owner_id, name, blake3) \
         SELECT id || '#' || id, id, id, blake3 FROM maps_photos WHERE length(blake3) = 64"
            .to_string(),
    );
    if table_exists(conn, "maps_photos_bookkeeping").await? {
        statements.push(
            // Every column but `held_version`, which an older store's
            // sidecar lacks until the open adds it; this edge is held at no
            // version.
            "INSERT INTO maps_photo_files_bookkeeping \
                    (id, fetched_at_utc, attempt_count, last_attempt_at_utc, last_error, \
                     volatile_payload, tz_offset) \
             SELECT b.id || '#' || b.id, b.fetched_at_utc, b.attempt_count, \
                    b.last_attempt_at_utc, b.last_error, b.volatile_payload, b.tz_offset \
               FROM maps_photos_bookkeeping b JOIN maps_photos p ON p.id = b.id \
              WHERE length(p.blake3) = 64"
                .to_string(),
        );
    }
    statements.push("ALTER TABLE maps_photos DROP COLUMN blake3".to_string());
    for statement in statements {
        // Audited: the edge table's own DDL and literals.
        Sql::dynamic(
            sql_id!("google_takeout.rung_maps_photo_files"),
            statement.clone(),
        )
        .query()
        .execute(&mut *conn)
        .await
        .with_context(|| format!("move maps_photos' media to an edge: {statement}"))?;
    }
    Ok(())
}

/// The two edges whose name was a file name that repeats.
const OWNER_KEYED: [&str; 2] = ["chat_attachments", "gemini_attachments"];

/// A Chat attachment's ref was its export name, which another group's
/// file can share, and a Gemini one's its file name, which a later export
/// can give another file; a key named by either could resolve to another
/// file's bytes. Each name becomes `<owner>/<name>`
/// ([`ChatAttachmentRow::attachment`]), with the row id, its sidecar row
/// and its problem rows moved to the id that makes. The shared ladder has
/// already named the columns `owner_id` and `name`, so a row is still
/// to move while its name does not start with its owner.
async fn attachments_keyed_by_owner(conn: &mut sqlx::SqliteConnection) -> anyhow::Result<()> {
    use anyhow::Context as _;
    let has_problems = table_exists(conn, "problems").await?;
    for table in OWNER_KEYED {
        if !table_exists(conn, table).await? {
            continue;
        }
        let new_id = "a.owner_id || '#' || a.owner_id || '/' || a.name";
        let unmoved = "substr(name, 1, length(owner_id) + 1) != owner_id || '/'";
        let mut statements = vec![];
        if table_exists(conn, &format!("{table}_bookkeeping")).await? {
            statements.push(format!(
                "UPDATE {table}_bookkeeping \
                    SET id = (SELECT {new_id} FROM {table} a WHERE a.id = {table}_bookkeeping.id) \
                  WHERE id IN (SELECT id FROM {table} WHERE {unmoved})"
            ));
        }
        if has_problems {
            statements.push(format!(
                "UPDATE problems \
                    SET scope_key = (SELECT '{table}:' || {new_id} FROM {table} a \
                                      WHERE '{table}:' || a.id = problems.scope_key) \
                  WHERE scope_key IN (SELECT '{table}:' || id FROM {table} WHERE {unmoved})"
            ));
        }
        statements.push(format!(
            "UPDATE {table} \
                SET name = owner_id || '/' || name, \
                    id = owner_id || '#' || owner_id || '/' || name \
              WHERE {unmoved}"
        ));
        for statement in statements {
            // Audited: tables and columns from `OWNER_KEYED`, literals.
            Sql::dynamic(
                sql_id!("google_takeout.rung_owner_keyed"),
                statement.clone(),
            )
            .query()
            .execute(&mut *conn)
            .await
            .with_context(|| format!("key {table} by owner: {statement}"))?;
        }
    }
    Ok(())
}

/// Whether `table` has `column`: a rung changes only the shape it finds.
async fn column_exists(
    conn: &mut sqlx::SqliteConnection,
    table: &str,
    column: &str,
) -> anyhow::Result<bool> {
    Ok(sql!(
        "google_takeout.rung_find_column",
        "SELECT EXISTS(SELECT 1 FROM sqlite_master m, pragma_table_info(m.name) c
                        WHERE m.type = 'table' AND m.name = ? AND c.name = ?)"
    )
    .query_scalar()
    .bind(table)
    .bind(column)
    .fetch_one(&mut *conn)
    .await?)
}

async fn table_exists(conn: &mut sqlx::SqliteConnection, name: &str) -> anyhow::Result<bool> {
    Ok(sql!(
        "google_takeout.rung_find_table",
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?)"
    )
    .query_scalar()
    .bind(name)
    .fetch_one(&mut *conn)
    .await?)
}

/// The feeds whose reader changed what it makes of an unchanged file:
/// a Maps photo's media, a saved place keyed by its address, entity
/// decoding in YouTube titles, Gemini's prompt and response.
pub const REREAD_V1: &[&str] = &[
    "google_takeout/maps_photos",
    "google_takeout/maps_saved_places",
    "google_takeout/youtube_watch_history",
    "google_takeout/gemini_apps",
];

/// The feeds whose timestamps name a zone: one the reader did not know
/// (`CEST`, `GMT+2`) left a YouTube watch or a Chat message with no time,
/// and a Gemini file unread.
pub const REREAD_V2: &[&str] = &[
    "google_takeout/youtube_watch_history",
    "google_takeout/gemini_apps",
    "google_takeout/google_chat",
];

/// A Chat message's earlier versions name files of their own, which the
/// reader now stores too.
pub const REREAD_V3: &[&str] = &["google_takeout/google_chat"];

/// A Voice file whose name leaves out its type (`<who> - <stamp>.html`)
/// or cuts it short (`<who> - Pla(3).html`) is now read by its markup.
/// A failed file was left unstamped, but the parts of a zipped export
/// were marked read, so only this brings it back.
pub const REREAD_V4: &[&str] = &["google_takeout/google_voice"];

/// A Voice message's, bill's and group conversation's ids hash their text
/// with blake3. The feed deletes what its files no longer hold, so reading
/// every file writes each under its new id and deletes it under the old.
pub const REREAD_V5: &[&str] = &["google_takeout/google_voice"];

/// A YouTube watch's, a Gemini entry's and a Play Books entry's id say when it was as an
/// instant, no longer as the export wrote it, whose zone changes twice a
/// year. Each feed deletes what its file no longer lists, so one read
/// writes every entry under its new id and deletes it under the old.
pub const REREAD_V8: &[&str] = &[
    "google_takeout/youtube_watch_history",
    "google_takeout/gemini_apps",
    "google_takeout/play_books",
];

/// The feeds whose files can be held in rows whole, which only a read of
/// the file can say, and the three whose entries now keep their HTML.
pub const REREAD_V9: &[&str] = &[
    "google_takeout/gemini_apps",
    "google_takeout/google_chat",
    "google_takeout/google_meet",
    "google_takeout/keep",
    "google_takeout/maps_photos",
    "google_takeout/maps_reviews",
    "google_takeout/maps_saved_lists",
    "google_takeout/maps_saved_places",
    "google_takeout/my_activity",
    "google_takeout/notebooklm",
    "google_takeout/play_store",
    "google_takeout/tasks",
    "google_takeout/youtube_subscriptions",
    "google_takeout/youtube_watch_history",
];

/// Delete these feeds' stamps from `ingested_files`, so the next sync
/// reads their files whole, as if new. The `google_takeout/archives`
/// rows, which archive parts were read, are deleted too, or an export
/// kept zipped would never be unpacked for that read.
async fn read_again(conn: &mut sqlx::SqliteConnection, scopes: &[&str]) -> anyhow::Result<()> {
    let has_cursor: bool = sql!("google_takeout.rung_read_again.find_ingested_files", "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'ingested_files')").query_scalar()
    .fetch_one(&mut *conn)
    .await?;
    if !has_cursor {
        return Ok(());
    }
    for scope in scopes.iter().chain([&super::unpack::SCOPE]) {
        sql!(
            "google_takeout.rung_read_again.delete_ingested_files",
            "DELETE FROM ingested_files WHERE scope = ?"
        )
        .query()
        .bind(scope)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use datalib_sql::{test_sql_id, Sql};
    #[test]
    fn namespace_is_stable() {
        // Stable bytes-to-bytes: same recipe always hashes to the
        // same id across runs and platforms.
        let a = ns_id("maps_review:abc:2026-06-04");
        let b = ns_id("maps_review:abc:2026-06-04");
        assert_eq!(a, b);
        assert_eq!(a.len(), 36); // hyphenated uuid
    }

    #[test]
    fn distinct_recipes_distinct_ids() {
        assert_ne!(
            ns_id("maps_review:abc:2026-06-04"),
            ns_id("maps_review:abc:2026-06-05"),
        );
    }

    /// Every file read again prunes its table by `file`, every chat
    /// group's messages by `group_id` and every Voice folder's messages
    /// by `folder`: each prune names its index, which must fit the
    /// column it searches, or `INDEXED BY` walks the index whole.
    #[tokio::test]
    async fn a_read_prunes_its_file_or_group_by_index() {
        use sqlx::Row;
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        for sql in full_ddl() {
            Sql::dynamic(test_sql_id!(), sql)
                .query()
                .execute(&pool)
                .await
                .unwrap();
        }
        for (table, column, index) in SCOPE_INDEXES {
            let sql = datalib_etl::prune::scope_ids_sql(
                table,
                datalib_etl::prune::Scope::by(index, &[(column, "x")]),
            );
            // Audited: a table and column of this module's constants.
            let plan: Vec<String> =
                Sql::dynamic(test_sql_id!(), format!("EXPLAIN QUERY PLAN {sql}"))
                    .query()
                    .bind("x")
                    .fetch_all(&pool)
                    .await
                    .unwrap()
                    .iter()
                    .map(|r| r.get::<String, _>("detail"))
                    .collect();
            let (start, end) = (
                format!("SEARCH {table} USING "),
                format!("INDEX {index} ({column}=?)"),
            );
            assert!(
                plan.iter()
                    .any(|d| d.starts_with(&start) && d.ends_with(&end)),
                "{sql}: {plan:?}"
            );
        }
        pool.close().await;
    }

    #[test]
    fn full_ddl_compiles_every_table() {
        let stmts = full_ddl();
        let blob = stmts.join("\n");
        for t in DATA_TABLES.iter().chain(EDGE_TABLES.iter()) {
            assert!(blob.contains(t), "missing DDL for {t}");
            assert!(
                blob.contains(&format!("{t}_bookkeeping")),
                "missing bookkeeping DDL for {t}",
            );
        }
        assert!(blob.contains("ingested_files"));
    }
}
