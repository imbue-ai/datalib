//! Raw-store schema for the `google_drive` provider. Every table keys on
//! Drive's own ids: a file by its file id, a revision and a comment by
//! `{file}#{their id}`, a capture by `{file}#{version}`. A file is held
//! at the Drive `version` it was captured for (`held_version` in
//! `files_bookkeeping`, `datalib_etl_web::owed`); nothing else carries a
//! version of its own.
//!
//! The native JSON of each captured version is a blob in the CAS,
//! gzipped, not a payload here: doltlite stores a large value whole, so a
//! one-cell edit to a 6 MB Sheet would cost 6 MB in this file and costs
//! about 44 KB in the CAS (docs/dev/plans/google_drive.md).

use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl::doltlite_raw::{self as dr, Migration, WirePayload, WirePayloadRow};
use datalib_etl::raw_index::RawIndex;
use datalib_etl_macros::{CasEdgeRow, RawTable, WirePayloadRow};

pub const FILES: &str = "files";
pub const REVISIONS: &str = "revisions";
pub const COMMENTS: &str = "comments";
pub const CAPTURES: &str = "captures";
pub const CAPTURE_PARTS: &str = "capture_parts";
pub const REVISION_EXPORTS: &str = "revision_exports";
pub const FOLDERS: &str = "folders";
pub const DRIVES: &str = "drives";
pub const FILE_PARENTS: &str = "file_parents";

pub const DATA_TABLES: &[&str] = &[
    FILES,
    REVISIONS,
    COMMENTS,
    CAPTURES,
    CAPTURE_PARTS,
    REVISION_EXPORTS,
    FOLDERS,
    DRIVES,
    FILE_PARENTS,
];

/// `files` — one row per file, keyed by Drive's file id: the file's
/// listing entry (`files(*)`) as of the newest version captured.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "files")]
pub struct FileRow {
    pub id_and_payload: WirePayload,
}

/// A file by the account, where the file names it: its address, a space, and
/// its name.
pub const FILES_BY_ACCOUNT: RawIndex = RawIndex::new(
    "files_by_account",
    FILES,
    "CASE WHEN {payload->$.owners[0].me} \
          THEN {payload->$.owners[0].emailAddress} || ' ' \
               || coalesce({payload->$.owners[0].displayName}, '') \
          WHEN {payload->$.lastModifyingUser.me} \
          THEN {payload->$.lastModifyingUser.emailAddress} || ' ' \
               || coalesce({payload->$.lastModifyingUser.displayName}, '') \
          WHEN {payload->$.sharingUser.me} \
          THEN {payload->$.sharingUser.emailAddress} || ' ' \
               || coalesce({payload->$.sharingUser.displayName}, '') END",
);

/// Fields of a listing entry that change between two reads of an
/// unedited file: a freshly signed thumbnail URL every time, avatar URLs
/// now and then, and `isAppAuthorized`, which says whether the app asking
/// created or opened the file, not anything about the file.
pub const FILE_VOLATILE_PATHS: &[dr::VolatilePath] = &[
    &["thumbnailLink"],
    &["isAppAuthorized"],
    &["lastModifyingUser", "photoLink"],
    &["sharingUser", "photoLink"],
    &["owners", dr::EVERY_ELEMENT, "photoLink"],
    &["permissions", dr::EVERY_ELEMENT, "photoLink"],
];

/// `revisions` — one row per revision Drive lists for a file, keyed
/// `{file_id}#{revision_id}`. Upserted on each capture and never
/// deleted, so a revision Google later merges away stays here. Empty for
/// a file the account may only comment on.
#[derive(Debug, Clone, RawTable)]
#[raw_table(table = "revisions")]
pub struct RevisionRow {
    pub id_and_payload: WirePayload,
    pub file_id: String,
}

pub const REVISION_VOLATILE_PATHS: &[dr::VolatilePath] = &[&["lastModifyingUser", "photoLink"]];

/// `comments` — one row per comment thread, keyed
/// `{file_id}#{comment_id}`, its replies inline as Drive returns them.
/// Listed with `includeDeleted`, so a deleted comment comes back marked
/// `deleted` rather than missing; never deleted here.
#[derive(Debug, Clone, RawTable)]
#[raw_table(table = "comments", index = "comments_by_file:file_id")]
pub struct CommentRow {
    pub id_and_payload: WirePayload,
    pub file_id: String,
}

pub const COMMENT_VOLATILE_PATHS: &[dr::VolatilePath] = &[
    &["author", "photoLink"],
    &["replies", dr::EVERY_ELEMENT, "author", "photoLink"],
];

/// `captures` — one row per version of a file a run captured, keyed
/// `{file_id}#{version}`. Append-only: the history of a file is these
/// rows, not this store's commit log.
///
/// - `version` is Drive's file `version` the listing named; the content
///   may be a little newer, if the file was edited while it was fetched.
/// - `modified_time` is the listing's `modifiedTime`.
/// - `head_revision_id` is the newest Drive revision listed at capture,
///   the number old-revision exports are asked for by.
///
/// The sidecar's `volatile_payload` holds what was taken out of the
/// native JSON because it moves with nothing edited: the image links, and
/// the JSON's own `revisionId` (Docs and Slides; Sheets have none), as
/// `{"image_links": {"<JSON pointer>": "<url>"}, "revision_id": "<token>"}`.
#[derive(Debug, Clone, RawTable)]
#[raw_table(table = "captures", index = "captures_by_file:file_id")]
pub struct CaptureRow {
    pub id: String,
    pub file_id: String,
    pub version: String,
    pub modified_time: Option<String>,
    pub head_revision_id: Option<String>,
}

impl CaptureRow {
    pub fn id_for(file_id: &str, version: &str) -> String {
        format!("{file_id}#{version}")
    }
}

/// `capture_parts` — the bytes of one capture in the CAS, keyed
/// `{owner_id}#{name}`, `owner_id` being the `captures` row's id. `name`
/// is one of:
///
/// - `native:<file id>` ([`native_part`]): the native API's JSON,
///   gzipped, with its image links and its `revisionId` taken out.
///   Google signs each link afresh on every read and can name an
///   unedited file's revision two ways, so left in they would make its
///   reads differ. A part stored before rung 4 still has its
///   `revisionId`;
/// - `export:<file id>.<ext>` ([`export_part`]): Drive's export in that
///   format;
/// - `image:<file id><JSON pointer>` ([`image_part`]): an image the
///   native JSON points at, by the file and where it points from.
///
/// A name is also its key in the blob store, `…/ref/capture_parts/
/// <part>`, so each names its file. Two captures of one file share each
/// key: a sync points it at the newer capture's bytes, but the pass over
/// every key an upgrade makes may point it at either.
///
/// `blake3` is NULL for an export Google declined to make (over its
/// 10 MB limit, or download turned off for this account) and for an
/// image larger than one plain download takes; the capture carries a
/// warning saying so.
#[derive(Debug, Clone, CasEdgeRow)]
#[cas_edge_row(table = "capture_parts")]
pub struct CapturePartRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub blake3: Option<String>,
}

/// `revision_exports` — Drive's export of one listed revision in the CAS,
/// keyed `{owner_id}#{name}`, `owner_id` being the `revisions` row's id
/// and `name` `export:<file id>:<revision>.<ext>`
/// ([`revision_export_part`]), the key in the blob store. Fetched through the revision's `exportLinks`
/// once: a revision's content does not change, so an edge is held at no
/// version and never asked for again. `blake3` is NULL for a revision
/// Drive no longer has the content of (a 404); a warning on the edge
/// says so.
#[derive(Debug, Clone, CasEdgeRow)]
#[cas_edge_row(table = "revision_exports")]
pub struct RevisionExportRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub blake3: Option<String>,
}

/// `folders` — one row per folder the account can see, keyed by Drive's
/// folder id: its listing entry (`id`, `name`, `parents`, `driveId`),
/// `parents` sorted. Every run lists every folder and upserts each, so a
/// rename or a move lands on the next run; a folder that leaves the
/// listing keeps its row. My Drive's own root is here too, read by
/// `files/root`, since a listing of folders never names it.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "folders")]
pub struct FolderRow {
    pub id_and_payload: WirePayload,
}

/// `drives` — one row per shared drive the account belongs to, keyed by
/// the drive's id: `drives.list`'s entry (`id`, `name`). A shared drive's
/// root folder has the drive's id, so it is what the top folders of that
/// drive name as their parent.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "drives")]
pub struct DriveRow {
    pub id_and_payload: WirePayload,
}

/// `file_parents` — the folders each listed file is in, keyed by file
/// id: `{"id", "parents"}` from this run's listing, `parents` sorted and
/// absent for a file in none. `files` holds the listing entry as of the
/// newest capture, and a move is not worth a capture, so this is
/// upserted from every run's listing and a move lands on the next run.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "file_parents")]
pub struct FileParentsRow {
    pub id_and_payload: WirePayload,
}

pub const NATIVE_CONTENT_TYPE: &str = "application/gzip";

pub fn native_part(file_id: &str) -> String {
    format!("native:{file_id}")
}

pub fn export_part(file_id: &str, extension: &str) -> String {
    format!("export:{file_id}.{extension}")
}

/// `revision` is Drive's id for the revision, not the `revisions` row's.
pub fn revision_export_part(file_id: &str, revision: &str, extension: &str) -> String {
    format!("export:{file_id}:{revision}.{extension}")
}

pub fn image_part(file_id: &str, pointer: &str) -> String {
    format!("image:{file_id}{pointer}")
}

/// The JSON pointer an image part of `file_id` was named for.
pub fn image_pointer<'a>(part: &'a str, file_id: &str) -> Option<&'a str> {
    part.strip_prefix("image:")?.strip_prefix(file_id)
}

/// The raw store's migration ladder (etl/README.md §"The migration
/// ladder").
pub const LADDER: &[Migration] = &[
    Migration {
        version: 1,
        name: "an image part is named by its file as well as its JSON pointer",
        apply: |conn| Box::pin(image_parts_name_their_file(conn)),
    },
    Migration {
        version: 2,
        name: "the indexes no statement reads are dropped",
        apply: |conn| Box::pin(dr::run_statements(conn, &UNREAD_INDEXES)),
    },
    Migration {
        version: 3,
        name: "a native or export part is named by its file, a revision's export by its revision",
        apply: |conn| Box::pin(native_and_export_parts_name_their_file(conn)),
    },
    Migration {
        version: 4,
        name: "a native file's revisionId moves to the capture's sidecar",
        apply: |conn| Box::pin(revision_id_to_the_sidecar(conn)),
    },
];

/// Rung 2.
const UNREAD_INDEXES: [dr::Statement; 2] = [
    dr::Statement {
        what: "dropping comments_by_file",
        sql: "DROP INDEX IF EXISTS comments_by_file",
    },
    dr::Statement {
        what: "dropping revisions_by_file",
        sql: "DROP INDEX IF EXISTS revisions_by_file",
    },
];

/// An image part was `image:<JSON pointer>`, which every file's capture
/// can name; as a key it could resolve to another file's image. It
/// becomes `image:<file id><JSON pointer>` ([`image_part`]), its row id,
/// its sidecar row and its problem rows moving with it. A part already
/// named so starts `image:` and a file id, never `image:/`, so a store
/// this ran on is left as it is.
async fn image_parts_name_their_file(conn: &mut sqlx::SqliteConnection) -> anyhow::Result<()> {
    use anyhow::Context as _;
    if !table_exists(conn, "capture_parts").await? {
        return Ok(());
    }
    let has_problems = table_exists(conn, "problems").await?;
    let new_part = "'image:' || (SELECT c.file_id FROM captures c WHERE c.id = p.owner_id) \
                    || substr(p.name, 7)";
    let statements = [
        (
            datalib_sql::sql_id!("google_drive.rung_image_parts_bookkeeping"),
            format!(
                "UPDATE capture_parts_bookkeeping \
                    SET id = (SELECT p.owner_id || '#' || {new_part} FROM capture_parts p \
                               WHERE p.id = capture_parts_bookkeeping.id) \
                  WHERE id IN (SELECT id FROM capture_parts WHERE name LIKE 'image:/%')"
            ),
        ),
        (
            datalib_sql::sql_id!("google_drive.rung_image_parts_problems"),
            format!(
                "UPDATE problems \
                    SET scope_key = (SELECT 'capture_parts:' || p.owner_id || '#' || {new_part} \
                                       FROM capture_parts p \
                                      WHERE 'capture_parts:' || p.id = problems.scope_key) \
                  WHERE scope_key IN (SELECT 'capture_parts:' || id FROM capture_parts \
                                       WHERE name LIKE 'image:/%')"
            ),
        ),
        (
            datalib_sql::sql_id!("google_drive.rung_image_parts"),
            "UPDATE capture_parts AS p \
                SET name = 'image:' || (SELECT c.file_id FROM captures c WHERE c.id = p.owner_id) \
                           || substr(p.name, 7), \
                    id = p.owner_id || '#image:' \
                         || (SELECT c.file_id FROM captures c WHERE c.id = p.owner_id) \
                         || substr(p.name, 7) \
              WHERE p.name LIKE 'image:/%'"
                .to_string(),
        ),
    ];
    for (id, statement) in statements {
        if !has_problems && statement.starts_with("UPDATE problems") {
            continue;
        }
        // Audited: literals of this function.
        datalib_sql::Sql::dynamic(id, statement.clone())
            .query()
            .execute(&mut *conn)
            .await
            .with_context(|| format!("name image parts by their file: {statement}"))?;
    }
    Ok(())
}

/// A capture's native part was `native.json.gz` and an export
/// `export.<ext>`, and an old revision's export `export.<ext>` too: as a
/// key in the blob store each named every file's, and answered whichever
/// was written last. Each becomes [`native_part`], [`export_part`] or
/// [`revision_export_part`], its row id, its sidecar row and its problem
/// rows moving with it. A part already named so has a `:` after its kind,
/// never a `.`, so a store this ran on is left as it is.
async fn native_and_export_parts_name_their_file(
    conn: &mut sqlx::SqliteConnection,
) -> anyhow::Result<()> {
    let has_problems = table_exists(conn, "problems").await?;
    let mut statements: Vec<dr::Statement> = Vec::new();
    for (table, rung) in [
        (CAPTURE_PARTS, &CAPTURE_PARTS_NAME_THEIR_FILE),
        (REVISION_EXPORTS, &REVISION_EXPORTS_NAME_THEIR_REVISION),
    ] {
        if !table_exists(conn, table).await? {
            continue;
        }
        let [sidecar, problems, rows] = rung;
        let copy = |s: &dr::Statement| dr::Statement {
            what: s.what,
            sql: s.sql,
        };
        statements.push(copy(sidecar));
        if has_problems {
            statements.push(copy(problems));
        }
        statements.push(copy(rows));
    }
    dr::run_statements(conn, &statements).await
}

/// The bookkeeping and problem rows are renamed first, while the part
/// still has the name they were filed under.
const CAPTURE_PARTS_NAME_THEIR_FILE: [dr::Statement; 3] = [
    dr::Statement {
        what: "renaming the sidecar rows of native and export parts",
        sql: "UPDATE capture_parts_bookkeeping
                 SET id = (SELECT p.owner_id || '#'
                                  || CASE WHEN p.name = 'native.json.gz' THEN 'native:' || c.file_id
                                          ELSE 'export:' || c.file_id || substr(p.name, 7) END
                             FROM capture_parts p JOIN captures c ON c.id = p.owner_id
                            WHERE p.id = capture_parts_bookkeeping.id)
               WHERE id IN (SELECT id FROM capture_parts
                             WHERE name = 'native.json.gz' OR name LIKE 'export.%')",
    },
    dr::Statement {
        what: "renaming the problems of native and export parts",
        sql: "UPDATE problems
                 SET scope_key = (SELECT 'capture_parts:' || p.owner_id || '#'
                                         || CASE WHEN p.name = 'native.json.gz'
                                                 THEN 'native:' || c.file_id
                                                 ELSE 'export:' || c.file_id || substr(p.name, 7) END
                                    FROM capture_parts p JOIN captures c ON c.id = p.owner_id
                                   WHERE 'capture_parts:' || p.id = problems.scope_key)
               WHERE scope_key IN (SELECT 'capture_parts:' || id FROM capture_parts
                                    WHERE name = 'native.json.gz' OR name LIKE 'export.%')",
    },
    dr::Statement {
        what: "naming native and export parts by their file",
        sql: "UPDATE capture_parts AS p
                 SET name = (SELECT CASE WHEN p.name = 'native.json.gz' THEN 'native:' || c.file_id
                                         ELSE 'export:' || c.file_id || substr(p.name, 7) END
                               FROM captures c WHERE c.id = p.owner_id),
                     id = p.owner_id || '#'
                          || (SELECT CASE WHEN p.name = 'native.json.gz' THEN 'native:' || c.file_id
                                          ELSE 'export:' || c.file_id || substr(p.name, 7) END
                                FROM captures c WHERE c.id = p.owner_id)
               WHERE p.name = 'native.json.gz' OR p.name LIKE 'export.%'",
    },
];

/// A `revisions` row's id is `{file}#{revision}`, so its export's part is
/// that id with `:` for `#`.
const REVISION_EXPORTS_NAME_THEIR_REVISION: [dr::Statement; 3] = [
    dr::Statement {
        what: "renaming the sidecar rows of revision exports",
        sql: "UPDATE revision_exports_bookkeeping
                 SET id = (SELECT r.owner_id || '#export:' || replace(r.owner_id, '#', ':')
                                  || substr(r.name, 7)
                             FROM revision_exports r WHERE r.id = revision_exports_bookkeeping.id)
               WHERE id IN (SELECT id FROM revision_exports WHERE name LIKE 'export.%')",
    },
    dr::Statement {
        what: "renaming the problems of revision exports",
        sql: "UPDATE problems
                 SET scope_key = (SELECT 'revision_exports:' || r.owner_id || '#export:'
                                         || replace(r.owner_id, '#', ':') || substr(r.name, 7)
                                    FROM revision_exports r
                                   WHERE 'revision_exports:' || r.id = problems.scope_key)
               WHERE scope_key IN (SELECT 'revision_exports:' || id FROM revision_exports
                                    WHERE name LIKE 'export.%')",
    },
    dr::Statement {
        what: "naming revision exports by their revision",
        sql: "UPDATE revision_exports
                 SET name = 'export:' || replace(owner_id, '#', ':') || substr(name, 7),
                     id = owner_id || '#export:' || replace(owner_id, '#', ':')
                          || substr(name, 7)
               WHERE name LIKE 'export.%'",
    },
];

/// `captures.native_revision_id` becomes `revision_id` in the capture's
/// `volatile_payload`.
async fn revision_id_to_the_sidecar(conn: &mut sqlx::SqliteConnection) -> anyhow::Result<()> {
    let has_column: bool = datalib_sql::sql!(
        "google_drive.rung_find_native_revision_id",
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('captures') \
                        WHERE name = 'native_revision_id')"
    )
    .query_scalar()
    .fetch_one(&mut *conn)
    .await?;
    if !has_column {
        return Ok(());
    }
    dr::run_statements(conn, &REVISION_ID_TO_THE_SIDECAR).await
}

const REVISION_ID_TO_THE_SIDECAR: [dr::Statement; 2] = [
    dr::Statement {
        what: "copying each capture's revision id to its sidecar",
        sql: "UPDATE captures_bookkeeping
                 SET volatile_payload = jsonb_set(
                         COALESCE(volatile_payload, jsonb('{}')), '$.revision_id',
                         (SELECT c.native_revision_id FROM captures c
                           WHERE c.id = captures_bookkeeping.id))
               WHERE id IN (SELECT id FROM captures WHERE native_revision_id IS NOT NULL)",
    },
    dr::Statement {
        what: "dropping captures.native_revision_id",
        sql: "ALTER TABLE captures DROP COLUMN native_revision_id",
    },
];

async fn table_exists(conn: &mut sqlx::SqliteConnection, name: &str) -> anyhow::Result<bool> {
    Ok(datalib_sql::sql!(
        "google_drive.rung_find_table",
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?)"
    )
    .query_scalar()
    .bind(name)
    .fetch_one(&mut *conn)
    .await?)
}

pub fn full_ddl() -> Vec<String> {
    let mut out: Vec<String> = vec![FileRow::ddl(), FILES_BY_ACCOUNT.create_sql()];
    out.extend(RevisionRow::all_ddl());
    out.extend(CommentRow::all_ddl());
    out.extend(CaptureRow::all_ddl());
    out.extend(CapturePartRow::all_ddl());
    out.extend(RevisionExportRow::all_ddl());
    out.push(FolderRow::ddl());
    out.push(DriveRow::ddl());
    out.push(FileParentsRow::ddl());
    for table in DATA_TABLES {
        out.push(dr::bookkeeping_ddl_for(table));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Guards the bake's reset-and-re-download check: two Docs made for a
    /// test listed `isAppAuthorized` true, then false after the reset,
    /// with nothing else about them changed.
    #[test]
    fn the_app_being_authorized_does_not_move_the_content_payload() {
        let doc = |authorized: bool| {
            json!({
                "id": "1TNGshortcuttarget",
                "name": "Shortcut target",
                "mimeType": "application/vnd.google-apps.document",
                "version": "7",
                "isAppAuthorized": authorized,
            })
        };
        let (before, before_volatile) = dr::split_volatile(&doc(true), FILE_VOLATILE_PATHS);
        let (after, after_volatile) = dr::split_volatile(&doc(false), FILE_VOLATILE_PATHS);
        assert_eq!(before, after, "isAppAuthorized reached the content payload");
        assert_ne!(before_volatile, after_volatile);
    }
}
