//! Raw-store schema for the Notion provider.
//!
//! There is no `blocks` table. A page's body is fetched already rendered
//! from `GET /v1/pages/{id}/markdown` and stored whole in
//! `page_markdown`, so the block tree is never mirrored.
//!
//! What a table holds, and at what version, is `held_version` in its
//! `_bookkeeping` sidecar (`datalib_etl_web::owed`): a page at its
//! `last_edited_time`, its body and its comments listing at the
//! `last_edited_time` they were read for, a user or a commented block at
//! no version (read once). No table carries a stamp of its own.

use datalib_etl::account::{self, AccountRow};
use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl::doltlite_raw::{self as dr, Migration, WirePayloadRow as _};
use datalib_etl::remote_media::{self, Text};
use datalib_etl_macros::CasEdgeRow;
use datalib_sql::{sql, sql_id, Sql};

pub const PAGES: &str = "pages";
pub const PAGE_MARKDOWN: &str = "page_markdown";
pub const PAGE_COMMENTS: &str = "page_comments_listings";
pub const COMMENTS: &str = "comments";
pub const COMMENT_ANCHORS: &str = "comment_anchors";
pub const USERS: &str = "users";
pub const ATTACHMENTS: &str = "notion_attachments";
pub const REMOTE_MEDIA: &str = "notion_remote_media";
pub const TREE: &str = "tree";

/// Names of the entity tables, in the order they should be iterated
/// for full-table operations (truncate, full-DDL composition, etc.).
pub const DATA_TABLES: &[&str] = &[
    PAGES,
    PAGE_MARKDOWN,
    PAGE_COMMENTS,
    COMMENTS,
    COMMENT_ANCHORS,
    USERS,
    account::TABLE,
    ATTACHMENTS,
    REMOTE_MEDIA,
    TREE,
];

/// `pages` — one row per Notion page UUID, holding the page *object*:
/// properties, parent, icon, cover, timestamps. For a database row —
/// most of a typical workspace — this is the whole record, because such
/// a page usually has no body at all. It is also the listing every
/// other table is owed against: a body, a comments listing and the
/// users a page names are all owed by the page's `last_edited_time`.
///
/// `in_trash` is whether Notion's trash holds the page now, as the trash
/// pass last found. The payload's `in_trash` is the object as last
/// returned, so a page deleted for good reads 0 here and true there.
///
/// PK choice: upstream Notion page UUID, dashed.
pub const PAGES_DDL: &str = "CREATE TABLE IF NOT EXISTS pages (
    id TEXT PRIMARY KEY,
    parent_type TEXT NULL,
    parent_id TEXT NULL,
    in_trash INTEGER NOT NULL DEFAULT 0,
    created_time TEXT NULL,
    last_edited_time TEXT NULL,
    url TEXT NULL,
    payload BLOB NULL
)";

/// `page_markdown` — the page body, as Notion's own enhanced markdown.
///
/// Its own table rather than a column on `pages` for two reasons:
/// `dolt_diff_page_markdown` then means exactly "the body changed",
/// distinct from "a property changed"; and the body is large, so
/// keeping it out leaves the properties diff cheap.
///
/// **The stored markdown never contains a signed URL.** Notion mints a
/// fresh `?X-Amz-…` signature on every fetch, so storing what the API
/// returned would make an unchanged page differ from itself on every
/// run and defeat incremental render. Every file URL is rewritten to
/// its slot — scheme + host + path — before it lands here. See
/// `ingest::slots`.
///
/// PK choice: the page UUID this is the body of.
pub const PAGE_MARKDOWN_DDL: &str = "CREATE TABLE IF NOT EXISTS page_markdown (
    id TEXT PRIMARY KEY,
    markdown TEXT NULL,
    truncated INTEGER NOT NULL DEFAULT 0,
    unresolved_block_ids TEXT NULL
)";

/// `page_comments_listings` — one row per page whose comments have been listed,
/// keyed by the page. The row is only its id: what the listing is held
/// at, the page's `last_edited_time` it was read for, is `held_version`
/// in its sidecar, and a listing that failed is an attempt there. Its
/// own row rather than the page's, so that the page being written again
/// does not clear a listing that failed.
pub const PAGE_COMMENTS_DDL: &str =
    "CREATE TABLE IF NOT EXISTS page_comments_listings (id TEXT PRIMARY KEY)";

/// `comments` — one row per Notion comment UUID.
///
/// One `GET /v1/comments?block_id={page_id}` returns a whole page's
/// discussions, including threads anchored to blocks inside it, so
/// `page_id` is the page the comment was collected for and `parent_id`
/// is the block (or page) it actually hangs off.
///
/// PK choice: upstream Notion comment UUID.
pub const COMMENTS_DDL: &str = "CREATE TABLE IF NOT EXISTS comments (
    id TEXT PRIMARY KEY,
    discussion_id TEXT NULL,
    parent_type TEXT NULL,
    parent_id TEXT NULL,
    page_id TEXT NULL,
    created_time TEXT NULL,
    last_edited_time TEXT NULL,
    payload BLOB NULL
)";

/// A page's comments, which a complete listing of the page prunes.
pub const COMMENTS_BY_PAGE: &str = "comments_page";

pub const COMMENTS_PAGE_INDEX_DDL: &str =
    "CREATE INDEX IF NOT EXISTS comments_page ON comments(page_id)";

/// So that a thread's comments are found without reading every one.
pub const COMMENTS_DISCUSSION_INDEX_DDL: &str =
    "CREATE INDEX IF NOT EXISTS comments_discussion ON comments(discussion_id)";

/// `users` — one row per Notion user a page or a comment names.
///
/// Filled one `GET /v1/users/{id}` at a time, once per id: `GET
/// /v1/users` (list all) is not available to personal access tokens,
/// which is what this provider authenticates with. Comment authors do
/// not depend on this — Notion resolves those on the comment itself —
/// but a page's `created_by` carries only an id. A user Notion answers
/// 404 for keeps an id-only row, so it is not asked for again.
///
/// PK choice: upstream Notion user UUID.
pub const USERS_DDL: &str = "CREATE TABLE IF NOT EXISTS users (
    id TEXT PRIMARY KEY,
    name TEXT NULL,
    payload BLOB NULL
)";

/// `comment_anchors` — the text a block-anchored comment hangs off.
///
/// A comment names a `block_id` and carries no quoted text, so without
/// this a thread's anchor is an opaque uuid. Filled by fetching
/// `GET /v1/blocks/{id}` for **commented blocks only** — one request per
/// commented block, not per block, which is a small number in practice
/// (11 across 25 pages in a measured workspace). A block Notion answers
/// 404 for keeps an id-only row.
///
/// PK choice: the block UUID the comment is parented by.
pub const COMMENT_ANCHORS_DDL: &str = "CREATE TABLE IF NOT EXISTS comment_anchors (
    id TEXT PRIMARY KEY,
    page_id TEXT NULL,
    block_type TEXT NULL,
    plain_text TEXT NULL
)";

/// `tree` — where each page sits: one row per page, database and block
/// that is a page's parent or further up, with its title and its own
/// parent. Render walks it to put the path above a page.
///
/// A page's row is written with the page and changes only when its
/// title, parent or kind does, so a parent edited without being renamed
/// re-renders none of the pages under it — which reading `pages` for
/// the path would. A database comes from the data-source object search
/// returns, or `GET /v1/databases/{id}`; a block (a column, a toggle, a
/// page this credential cannot see) from `GET /v1/blocks/{id}`, once.
/// One Notion answers 404 or 403 for keeps an id-only row.
///
/// PK choice: the Notion id. A database row's `parent_id` is its
/// database's id, as `pages` stores it.
pub const TREE_DDL: &str = "CREATE TABLE IF NOT EXISTS tree (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    title TEXT NULL,
    parent_type TEXT NULL,
    parent_id TEXT NULL,
    created_time TEXT NULL
)";

/// What a `tree` row is. Only a `page` is a page this store holds, and
/// so a document render writes; an `unmirrored_page` is one roots mode
/// placed from the search and does not mirror; a block may be a page
/// this credential cannot list.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, strum::EnumString, strum::IntoStaticStr, strum::VariantArray,
)]
#[strum(serialize_all = "snake_case")]
pub enum TreeKind {
    Page,
    UnmirroredPage,
    Database,
    Block,
}

impl TreeKind {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// `None` for a spelling this build does not know.
    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }
}

/// Writes the `tree` row of each page `filter` picks out of `pages`. The
/// one place a page's title is read in ingest: from its `title`-typed
/// property.
pub fn tree_rows_of_pages_sql(filter: &str) -> String {
    format!(
        "INSERT INTO tree (id, kind, title, parent_type, parent_id, created_time) \
         SELECT p.id, 'page', \
            (SELECT group_concat(json_extract(t.value, '$.plain_text'), '') \
               FROM json_each(p.payload, '$.properties') pr, json_each(pr.value, '$.title') t \
              WHERE json_extract(pr.value, '$.type') = 'title'), \
            p.parent_type, p.parent_id, p.created_time \
         FROM pages p WHERE p.payload IS NOT NULL AND ({filter}) \
         ON CONFLICT(id) DO UPDATE SET {TREE_UPDATE}"
    )
}

/// Writes the `tree` row of a page roots mode's search listed, from its
/// object (bound as JSON): an `unmirrored_page`, unless the store holds
/// the page, whose row stays a `page`. Its title is read as
/// [`tree_rows_of_pages_sql`] reads it, so a held page's row written
/// again from the search is unchanged.
pub const TREE_ROW_OF_LISTED_PAGE_SQL: Sql = sql!(
    "notion.insert_tree_row_of_listed_page",
    "INSERT INTO tree \
        (id, kind, title, parent_type, parent_id, created_time) \
     VALUES (?, 'unmirrored_page', \
        (SELECT group_concat(json_extract(t.value, '$.plain_text'), '') \
           FROM json_each(?, '$.properties') pr, json_each(pr.value, '$.title') t \
          WHERE json_extract(pr.value, '$.type') = 'title'), \
        ?, ?, ?) \
     ON CONFLICT(id) DO UPDATE SET \
        kind = CASE WHEN tree.kind = 'page' THEN 'page' ELSE excluded.kind END, \
        title = excluded.title, parent_type = excluded.parent_type, \
        parent_id = excluded.parent_id, created_time = excluded.created_time"
);

/// Writes the `tree` row of a page seen as a block, its title bound:
/// an `unmirrored_page`, unless the store holds the page.
pub const TREE_ROW_OF_PLACED_PAGE_SQL: Sql = sql!(
    "notion.upsert_tree_row_of_placed_page",
    "INSERT INTO tree \
        (id, kind, title, parent_type, parent_id, created_time) \
     VALUES (?, 'unmirrored_page', ?, ?, ?, ?) \
     ON CONFLICT(id) DO UPDATE SET \
        kind = CASE WHEN tree.kind = 'page' THEN 'page' ELSE excluded.kind END, \
        title = excluded.title, parent_type = excluded.parent_type, \
        parent_id = excluded.parent_id, created_time = excluded.created_time"
);

/// `listed_pages` — every page roots mode listed, by the walk down from
/// the roots or by the search, at the `last_edited_time` it was listed at, its `version`: what a page under a root is owed
/// against. Its own table, not a `tree` column, because `tree` changes
/// only when a title or a parent does, and render reads it for every
/// page under a parent.
///
/// PK choice: the page's Notion id.
pub const LISTED_PAGES_DDL: &str = datalib_etl_web::listing_ddl!("listed_pages");

/// The `ON CONFLICT` half of every `tree` write. Doltlite diffs by
/// content, so a row written again unchanged names no change for render.
pub const TREE_UPDATE: &str = "kind = excluded.kind, title = excluded.title, \
    parent_type = excluded.parent_type, parent_id = excluded.parent_id, \
    created_time = excluded.created_time";

/// `notion_attachments` — a file a page (`owner_id`) holds, written with
/// the body that names it.
///
/// `name` is the attachment's **slot**: the unsigned URL, query
/// string discarded. That is the one identifier upstream keeps stable —
/// the signature rotates hourly and the bytes can be replaced in place
/// — so it is what both the stored markdown and this edge are keyed on.
/// An edge without bytes is what the attachment loop owes.
#[derive(Debug, Clone, CasEdgeRow)]
#[cas_edge_row(table = "notion_attachments")]
pub struct NotionAttachmentRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub blake3: Option<String>,
}

/// `notion_remote_media` — an edge from a page to an image or a video its
/// body loads from another host (`datalib_etl::remote_media`), keyed by
/// the URL as it is fetched. Listed with the body; `blake3` is NULL until
/// a person lets it load and the download fetches it. An upload is an
/// attachment, never one of these.
#[derive(Debug, Clone, CasEdgeRow)]
#[cas_edge_row(table = "notion_remote_media")]
pub struct NotionRemoteMediaRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub blake3: Option<String>,
}

/// The remote media a stored body loads, as its download lists them and
/// its render points them at their keys: what the shared reader finds in
/// its markdown, less its uploads' slots.
pub fn remote_urls(markdown: &str) -> Vec<String> {
    remote_media::urls(Text::Markdown, markdown)
        .into_iter()
        .filter(|url| !super::slots::is_slot(url))
        .collect()
}

/// The page and the slot of an attachment edge's key.
pub fn split_edge_key(key: &str) -> Option<(&str, &str)> {
    key.split_once('#')
}

/// The raw store's migration ladder (etl/README.md §"The migration
/// ladder").
pub const LADDER: &[Migration] = &[
    Migration {
        version: 1,
        name: "what each table holds is its sidecar's held_version",
        apply: |conn| Box::pin(held_into_the_sidecar(conn)),
    },
    Migration {
        version: 2,
        name: "every page held has its row in tree",
        apply: |conn| Box::pin(pages_into_the_tree(conn)),
    },
    Migration {
        version: 3,
        name: "a body whose holes this build can do better with is owed",
        apply: |conn| Box::pin(bodies_with_holes_are_owed(conn)),
    },
    Migration {
        version: 4,
        name: "the remote media each held body loads",
        apply: |conn| Box::pin(list_remote_media(conn)),
    },
    Migration {
        version: 5,
        name: "the indexes no statement reads are dropped",
        apply: |conn| Box::pin(dr::run_statements(conn, &UNREAD_INDEXES)),
    },
    Migration {
        version: 6,
        name: "self_identity becomes account, keyed by the bot's id",
        apply: |conn| {
            Box::pin(async move {
                account::carry_into_account(conn, "self_identity").await?;
                account::rekey_me(conn, "id").await
            })
        },
    },
    Migration {
        version: 7,
        name: "a kept listing's stamp is its version; page_comments is page_comments_listings",
        apply: |conn| {
            Box::pin(async move {
                dr::rename_columns(conn, "listed_pages", &[("last_edited_time", "version")])
                    .await?;
                dr::rename_record_table(conn, "page_comments", PAGE_COMMENTS).await
            })
        },
    },
    Migration {
        version: 8,
        name: "a thread's comments are found by an index",
        apply: |conn| Box::pin(dr::run_statements(conn, &THREAD_INDEX)),
    },
];

/// Rung 8.
const THREAD_INDEX: [dr::Statement; 1] = [dr::Statement {
    what: "indexing comments by discussion",
    sql: COMMENTS_DISCUSSION_INDEX_DDL,
}];

/// Rung 5.
const UNREAD_INDEXES: [dr::Statement; 3] = [
    dr::Statement {
        what: "dropping pages_parent",
        sql: "DROP INDEX IF EXISTS pages_parent",
    },
    dr::Statement {
        what: "dropping pages_last_edited",
        sql: "DROP INDEX IF EXISTS pages_last_edited",
    },
    dr::Statement {
        what: "dropping comments_discussion",
        sql: "DROP INDEX IF EXISTS comments_discussion",
    },
];

/// Rung 4. A held body is not asked for again until its page is edited,
/// so the remote media of each one is listed here, from the markdown the
/// store holds.
async fn list_remote_media(conn: &mut sqlx::SqliteConnection) -> anyhow::Result<()> {
    remote_media::add_tables::<NotionRemoteMediaRow>(conn).await?;
    let bodies: Vec<(String, Option<String>)> = sql!(
        "notion.migrate_remote_media.list_bodies",
        "SELECT id, markdown FROM page_markdown"
    )
    .query_as()
    .fetch_all(&mut *conn)
    .await?;
    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
    for (id, markdown) in bodies {
        let urls = remote_urls(markdown.as_deref().unwrap_or(""));
        remote_media::list::<NotionRemoteMediaRow>(&mut tx, &id, &urls, false).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Rung 3. A held body is not asked for again until its page is edited,
/// so one stored before holes were filled in place, and links kept, would
/// stay as it is and report nothing. Those bodies are read again once.
async fn bodies_with_holes_are_owed(conn: &mut sqlx::SqliteConnection) -> anyhow::Result<()> {
    let rows: Vec<(String, Option<String>, Option<String>)> = sql!(
        "notion.migrate_holes.list_bodies_with_holes",
        "SELECT id, markdown, unresolved_block_ids FROM page_markdown \
         WHERE markdown LIKE '%<unknown%' \
            OR (unresolved_block_ids IS NOT NULL AND unresolved_block_ids NOT IN ('', '[]'))"
    )
    .query_as()
    .fetch_all(&mut *conn)
    .await?;
    for (id, markdown, unresolved) in rows {
        let unresolved: serde_json::Value = unresolved
            .and_then(|u| serde_json::from_str(&u).ok())
            .unwrap_or_default();
        let body = super::markdown::parse(&serde_json::json!({
            "markdown": markdown,
            "unresolved_block_ids": unresolved,
        }));
        if body.has_holes_that_matter() {
            sql!(
                "notion.migrate_holes.mark_body_owed",
                "UPDATE page_markdown_bookkeeping SET held_version = NULL WHERE id = ?"
            )
            .query()
            .bind(&id)
            .execute(&mut *conn)
            .await?;
        }
    }
    Ok(())
}

/// Rung 2. A store from before `tree` holds pages whose rows it lacks,
/// and a search walk past them never lists them again; each gets its
/// row, held, as storing it now would. Their databases and blocks are
/// the next run's to fetch.
async fn pages_into_the_tree(conn: &mut sqlx::SqliteConnection) -> anyhow::Result<()> {
    for ddl in [TREE_DDL.to_string(), dr::bookkeeping_ddl_for(TREE)] {
        // Audited: this module's own DDL.
        Sql::dynamic(sql_id!("notion.migrate_tree.create_tree_tables"), ddl)
            .query()
            .execute(&mut *conn)
            .await?;
    }
    // Audited: a constant filter.
    Sql::dynamic(
        sql_id!("notion.migrate_tree.place_all_pages_in_tree"),
        tree_rows_of_pages_sql("true"),
    )
    .query()
    .execute(&mut *conn)
    .await?;
    let (now, offset) = datalib_time::IsoOffsetTimestamp::now_local().to_utc_and_offset();
    sql!(
        "notion.migrate_tree.hold_all_tree_rows",
        "INSERT INTO tree_bookkeeping (id, attempt_count, fetched_at_utc, tz_offset) \
         SELECT id, 0, ?, ? FROM tree WHERE true ON CONFLICT(id) DO NOTHING"
    )
    .query()
    .bind(&now)
    .bind(&offset)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Rung 1. A page object was held by having a payload, a body by a
/// `source_last_edited_time` column of its own, and a comments listing
/// by nothing at all: a failed one was a mark on the page's row. Each
/// becomes a `held_version` in its sidecar; a page stub whose object
/// never fetched goes; the search mark goes, so the next run lists the
/// workspace whole once (its listing requests only: what is held stays
/// held).
async fn held_into_the_sidecar(conn: &mut sqlx::SqliteConnection) -> anyhow::Result<()> {
    let has = |table: &'static str| {
        sql!(
            "notion.migrate_held.table_exists",
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?)"
        )
        .query_scalar::<bool>()
        .bind(table)
    };
    for ddl in [
        PAGE_COMMENTS_DDL.to_string(),
        dr::bookkeeping_ddl_for(PAGE_COMMENTS),
        datalib_etl_web::coverage::DDL.to_string(),
    ] {
        // Audited: this module's own DDL.
        Sql::dynamic(sql_id!("notion.migrate_held.create_comment_tables"), ddl)
            .query()
            .execute(&mut *conn)
            .await?;
    }
    for table in [PAGES, PAGE_MARKDOWN] {
        let has_column: bool = sql!(
            "notion.migrate_held.has_held_version_column",
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name = 'held_version')"
        )
        .query_scalar()
        .bind(format!("{table}_bookkeeping"))
        .fetch_one(&mut *conn)
        .await?;
        if !has_column {
            // Audited: `table` is one of this module's constants.
            Sql::dynamic(
                sql_id!("notion.migrate_held.add_held_version_column"),
                format!("ALTER TABLE {table}_bookkeeping ADD COLUMN held_version TEXT NULL"),
            )
            .query()
            .execute(&mut *conn)
            .await?;
        }
    }
    let problems = has("problems").fetch_one(&mut *conn).await?;
    let (now, _) = datalib_time::IsoOffsetTimestamp::now_local().to_utc_and_offset();

    // A stub without an object is nothing the new listing knows of.
    if problems {
        sql!(
            "notion.migrate_held.delete_problems_of_stubs",
            "DELETE FROM problems WHERE scope_kind = ? \
             AND scope_key IN (SELECT 'pages:' || id FROM pages WHERE payload IS NULL)"
        )
        .query()
        .bind(datalib_problems::ScopeKind::Entity.as_str())
        .execute(&mut *conn)
        .await?;
    }
    sql!(
        "notion.migrate_held.delete_stub_sidecars",
        "DELETE FROM pages_bookkeeping WHERE id IN (SELECT id FROM pages WHERE payload IS NULL)"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    sql!(
        "notion.migrate_held.delete_page_stubs",
        "DELETE FROM pages WHERE payload IS NULL"
    )
    .query()
    .execute(&mut *conn)
    .await?;

    // Comments were listed with the page, so a page is held for them
    // unless its row says the listing failed, or the credential could
    // not read comments at all.
    let forbidden = problems
        && sql!(
            "notion.migrate_held.comments_listing_forbidden",
            "SELECT EXISTS(SELECT 1 FROM problems WHERE scope_key = 'listing:comments')"
        )
        .query_scalar::<bool>()
        .fetch_one(&mut *conn)
        .await?;
    if !forbidden {
        sql!(
            "notion.migrate_held.list_comments_of_pages",
            "INSERT INTO page_comments_listings (id) \
             SELECT p.id FROM pages p LEFT JOIN pages_bookkeeping b ON b.id = p.id \
             WHERE b.last_error IS NULL OR b.last_error NOT LIKE 'comments: %'"
        )
        .query()
        .execute(&mut *conn)
        .await?;
        sql!("notion.migrate_held.hold_page_comments", "INSERT INTO page_comments_listings_bookkeeping (id, attempt_count, fetched_at_utc, held_version) \
             SELECT p.id, 0, ?, p.last_edited_time FROM page_comments_listings c JOIN pages p ON p.id = c.id").query()
        .bind(&now)
        .execute(&mut *conn)
        .await?;
    }

    // Every page with an object is held at its last_edited_time, and
    // the failures its row carried are owed listings now.
    sql!(
        "notion.migrate_held.hold_pages",
        "INSERT INTO pages_bookkeeping (id, attempt_count, fetched_at_utc, held_version) \
         SELECT id, 0, ?, last_edited_time FROM pages WHERE true \
         ON CONFLICT(id) DO UPDATE SET held_version = excluded.held_version, \
            fetched_at_utc = COALESCE(pages_bookkeeping.fetched_at_utc, excluded.fetched_at_utc), \
            last_error = NULL"
    )
    .query()
    .bind(&now)
    .execute(&mut *conn)
    .await?;
    if problems {
        sql!(
            "notion.migrate_held.delete_page_problems",
            "DELETE FROM problems WHERE scope_kind = ? AND scope_key LIKE 'pages:%'"
        )
        .query()
        .bind(datalib_problems::ScopeKind::Entity.as_str())
        .execute(&mut *conn)
        .await?;
    }

    // A body is held at the stamp its row carried; a stub that never
    // fetched carried none and stays owed.
    sql!("notion.migrate_held.hold_page_markdown", "INSERT INTO page_markdown_bookkeeping (id, attempt_count, fetched_at_utc, held_version) \
         SELECT id, 0, ?, source_last_edited_time FROM page_markdown \
         WHERE source_last_edited_time IS NOT NULL \
         ON CONFLICT(id) DO UPDATE SET held_version = excluded.held_version, \
            fetched_at_utc = COALESCE(page_markdown_bookkeeping.fetched_at_utc, excluded.fetched_at_utc)").query()
    .bind(&now)
    .execute(&mut *conn)
    .await?;
    sql!(
        "notion.migrate_held.drop_source_edited_column",
        "ALTER TABLE page_markdown DROP COLUMN source_last_edited_time"
    )
    .query()
    .execute(&mut *conn)
    .await?;

    for (table, sql) in [
        (
            "sync_scope_state",
            "DELETE FROM sync_scope_state WHERE scope = 'workspace'",
        ),
        (
            "sync_scope_config",
            "DELETE FROM sync_scope_config WHERE scope = 'notion:download'",
        ),
    ] {
        if has(table).fetch_one(&mut *conn).await? {
            Sql::dynamic(sql_id!("notion.migrate_held.forget_workspace_cursors"), sql)
                .query()
                .execute(&mut *conn)
                .await?;
        }
    }
    Ok(())
}

/// Compose the full DDL list passed to
/// [`datalib_etl::doltlite_raw::open`].
pub fn full_ddl() -> Vec<String> {
    let mut out: Vec<String> = vec![
        PAGES_DDL.to_string(),
        PAGE_MARKDOWN_DDL.to_string(),
        PAGE_COMMENTS_DDL.to_string(),
        COMMENTS_DDL.to_string(),
        COMMENTS_PAGE_INDEX_DDL.to_string(),
        COMMENTS_DISCUSSION_INDEX_DDL.to_string(),
        COMMENT_ANCHORS_DDL.to_string(),
        USERS_DDL.to_string(),
        AccountRow::ddl(),
        TREE_DDL.to_string(),
        LISTED_PAGES_DDL.to_string(),
        datalib_etl_web::coverage::DDL.to_string(),
    ];
    out.extend(NotionAttachmentRow::all_ddl());
    out.extend(NotionRemoteMediaRow::all_ddl());
    for table in DATA_TABLES {
        out.push(dr::bookkeeping_ddl_for(table));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl::bulk::BulkUpsertable;

    #[test]
    fn the_edge_table_is_named_once() {
        assert_eq!(NotionAttachmentRow::TABLE, ATTACHMENTS);
        assert_eq!(
            split_edge_key("page-1#https://files.notion.so/a.png"),
            Some(("page-1", "https://files.notion.so/a.png"))
        );
    }
}
