//! Raw-store schema for the `markdown` provider.

use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl::doltlite_raw::{self as dr, Migration};
use datalib_etl_macros::{CasEdgeRow, RawTable};

/// The tables a row of which a scan writes, each with a `_bookkeeping`
/// sidecar.
pub const DATA_TABLES: &[&str] = &[MARKDOWN_FILES, MARKDOWN_SCAN_META];

pub const MARKDOWN_FILES: &str = "markdown_files";
pub const MARKDOWN_SCAN_META: &str = "markdown_scan_meta";
pub const MARKDOWN_ATTACHMENTS: &str = "markdown_attachments";
/// The notes and images whose file is gone and which are kept, by path. The
/// row of each in the tables above stays as it was
/// (`datalib_etl_files::deleted_files`).
pub const MARKDOWN_DELETED_FILES: &str = "markdown_deleted_files";

/// One row per markdown file under the scan root, keyed by its path
/// relative to the root, slash-separated (`Projects/Warp core.md`). A
/// note *is* its path: editing it rewrites this row, and renaming or
/// moving it is a new row and the old one deleted, which is what a
/// person sees in an editor like Obsidian too.
///
/// `text` is the file's whole content, so the store keeps every version
/// a sync read and render never reads the file again. `blake3` and
/// `size_bytes` are of the bytes read; `text` is those bytes as UTF-8, with any
/// byte that is not replaced by U+FFFD (and a problem saying so).
/// `modified_at` is the file's mtime, a Unix stamp that names no clock,
/// so it ends in `Z`.
#[derive(Debug, Clone, PartialEq, Eq, RawTable)]
#[raw_table(table = "markdown_files")]
pub struct MarkdownFileRow {
    pub id: String,
    pub blake3: String,
    pub size_bytes: i64,
    pub modified_at: Option<String>,
    pub text: String,
}

/// Where the scan ran: one row, keyed by the source's id. Render reads it
/// to give each note a `file://` link to where it is on disk.
#[derive(Debug, Clone, PartialEq, Eq, RawTable)]
#[raw_table(table = "markdown_scan_meta")]
pub struct MarkdownScanMetaRow {
    pub id: String,
    pub root: String,
}

/// An image under the folder, by its path there (`name`), in its folder
/// (`owner_id`, `""` at the top, which nothing looks an image up by, so
/// it has no index): its bytes are in the blob store beside this one,
/// under `blake3`. A page shows it at its key,
/// `/data/<group>/ingest/ref/markdown_attachments/<path>`, which names the
/// path, not where the folder is.
#[derive(Debug, Clone, PartialEq, Eq, CasEdgeRow)]
#[cas_edge_row(table = "markdown_attachments", owner_index = false)]
pub struct MarkdownAttachmentRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub blake3: Option<String>,
}

impl MarkdownAttachmentRow {
    pub fn new(path: &str, blake3: String) -> Self {
        let folder = path.rsplit_once('/').map_or("", |(dir, _)| dir);
        Self {
            id: Self::pk_recipe(folder, path),
            owner_id: folder.to_string(),
            name: path.to_string(),
            blake3: Some(blake3),
        }
    }
}

/// The raw store's migration ladder (etl/README.md §"The migration
/// ladder").
pub const LADDER: &[Migration] = &[
    Migration {
        version: 1,
        name: "the indexes no statement reads are dropped",
        apply: |conn| Box::pin(dr::run_statements(conn, &UNREAD_INDEXES)),
    },
    Migration {
        version: 2,
        name: "markdown_files.size is size_bytes",
        apply: |conn| {
            Box::pin(dr::rename_columns(
                conn,
                MARKDOWN_FILES,
                &[("size", "size_bytes")],
            ))
        },
    },
    Migration {
        version: 3,
        name: "markdown_scan_meta.abs_root is root: it is the folder as the config names it, often relative",
        apply: |conn| {
            Box::pin(dr::rename_columns(
                conn,
                "markdown_scan_meta",
                &[("abs_root", "root")],
            ))
        },
    },
];

/// Rung 1.
const UNREAD_INDEXES: [dr::Statement; 1] = [dr::Statement {
    what: "dropping markdown_attachments_by_folder",
    sql: "DROP INDEX IF EXISTS markdown_attachments_by_folder",
}];

pub fn full_ddl() -> Vec<String> {
    let mut out = vec![
        MarkdownFileRow::ddl(),
        MarkdownScanMetaRow::ddl(),
        // The resume cursor: a file whose bytes this source already
        // stored is not read into a row again.
        datalib_etl_files::file_checkpoint::INGESTED_FILES_DDL.to_string(),
        datalib_etl_files::deleted_files::ddl(MARKDOWN_DELETED_FILES),
    ];
    out.extend(
        DATA_TABLES
            .iter()
            .map(|t| datalib_etl::doltlite_raw::bookkeeping_ddl_for(t)),
    );
    out.extend(MarkdownAttachmentRow::all_ddl());
    out
}
