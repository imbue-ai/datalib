//! Doltlite-backed raw store for the Notion provider: what each table
//! lists for the loop that fills the next, and how a flush of fetched
//! records is written. Every write a fetcher makes is in the
//! transaction `datalib_etl_web::owed` hands it, which then records what is
//! held; nothing here stamps a record done on its own.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use serde_json::Value;
use sqlx::{Row, Sqlite, Transaction};

use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl::doltlite_raw::{self as dr};
use datalib_etl::prune::Scope;
use datalib_etl_web::owed::{self, Listed};

pub use datalib_etl::doltlite_raw::db_path_for;

use super::schema_raw::{
    full_ddl, tree_rows_of_pages_sql, NotionAttachmentRow, TreeKind, ATTACHMENTS, COMMENTS,
    COMMENTS_BY_PAGE, LADDER, PAGES, TREE, TREE_ROW_OF_LISTED_PAGE_SQL,
    TREE_ROW_OF_PLACED_PAGE_SQL, TREE_UPDATE,
};
use datalib_sql::{sql, sql_id, Sql};
use datalib_time::IsoOffsetTimestamp;

datalib_etl::raw_db!(pub RawDb: CasEntityStore, full_ddl(), LADDER);

/// One page object as `pages` stores it.
#[derive(Debug, Clone, Default)]
pub struct PageUpsert {
    pub id: String,
    pub parent_type: Option<String>,
    pub parent_id: Option<String>,
    pub in_trash: bool,
    pub created_time: Option<String>,
    pub last_edited_time: Option<String>,
    pub url: Option<String>,
    pub payload: String,
}

impl PageUpsert {
    /// `None` for an object with no id.
    pub fn from_object(page: &Value) -> Option<Self> {
        let text = |key: &str| page.get(key).and_then(Value::as_str).map(String::from);
        let id = text("id")?;
        let parent = page.get("parent");
        Some(Self {
            id,
            parent_type: parent
                .and_then(|p| p.get("type"))
                .and_then(Value::as_str)
                .map(String::from),
            parent_id: parent.and_then(parent_id_of),
            in_trash: page
                .get("in_trash")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            created_time: text("created_time"),
            last_edited_time: text("last_edited_time"),
            url: text("url"),
            payload: page.to_string(),
        })
    }

    pub fn listed(&self) -> Listed {
        Listed::new(self.id.clone(), self.last_edited_time.clone())
    }
}

/// One `tree` row for a database or a block. A page's row is written
/// from its stored object (`tree_rows_of_pages_sql`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeUpsert {
    pub id: String,
    pub kind: TreeKind,
    pub title: Option<String>,
    pub parent_type: Option<String>,
    pub parent_id: Option<String>,
}

impl TreeUpsert {
    /// What a data-source object from search says of its database: its
    /// title, and the database's own parent. `None` for one that names
    /// no database.
    pub fn from_data_source(ds: &Value) -> Option<Self> {
        let id = ds.get("parent")?.get("database_id")?.as_str()?;
        Some(Self::with_parent(
            id,
            TreeKind::Database,
            plain_title(ds.get("title")),
            ds.get("database_parent"),
        ))
    }

    /// A database object, from `GET /v1/databases/{id}`.
    pub fn from_database(id: &str, db: &Value) -> Self {
        Self::with_parent(
            id,
            TreeKind::Database,
            plain_title(db.get("title")),
            db.get("parent"),
        )
    }

    /// A block object, from `GET /v1/blocks/{id}` or a children listing.
    /// A child database is the database; any other block carries no
    /// title, and the path walks through it without showing it.
    pub fn from_block(id: &str, block: &Value) -> Self {
        let kind = match block.get("type").and_then(Value::as_str) {
            Some("child_database") => TreeKind::Database,
            _ => TreeKind::Block,
        };
        Self::with_parent(id, kind, block_title(block), block.get("parent"))
    }

    /// One Notion would not show: kept so it is not asked for again.
    pub fn unknown(id: &str, kind: TreeKind) -> Self {
        Self::with_parent(id, kind, None, None)
    }

    fn with_parent(
        id: &str,
        kind: TreeKind,
        title: Option<String>,
        parent: Option<&Value>,
    ) -> Self {
        Self {
            id: id.to_string(),
            kind,
            title,
            parent_type: parent
                .and_then(|p| p.get("type"))
                .and_then(Value::as_str)
                .map(String::from),
            parent_id: parent.and_then(parent_id_of),
        }
    }
}

/// The title a child page or child database block carries.
fn block_title(block: &Value) -> Option<String> {
    block
        .get("type")
        .and_then(Value::as_str)
        .and_then(|t| block.get(t))
        .and_then(|b| b.get("title"))
        .and_then(Value::as_str)
        .map(String::from)
}

/// A page seen as a block: a `child_page` in its parent's children, or
/// any page asked for by `GET /v1/blocks/{id}`. A page's block carries
/// the page's own `last_edited_time` (measured equal on the five pages
/// tried, a database row and a page at the top of the workspace among
/// them), so it is listed at that stamp, as search lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacedPage {
    pub id: String,
    pub title: Option<String>,
    pub parent_type: Option<String>,
    pub parent_id: Option<String>,
    pub created_time: Option<String>,
    pub last_edited_time: Option<String>,
}

/// Where one block places something in `tree`: a page, listed at its
/// stamp, or a database or a block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placed {
    Page(PlacedPage),
    Other(TreeUpsert),
}

impl Placed {
    pub fn from_block(id: &str, block: &Value) -> Self {
        if block.get("type").and_then(Value::as_str) != Some("child_page") {
            return Placed::Other(TreeUpsert::from_block(id, block));
        }
        let text = |key: &str| block.get(key).and_then(Value::as_str).map(String::from);
        let tree = TreeUpsert::with_parent(id, TreeKind::Block, None, block.get("parent"));
        Placed::Page(PlacedPage {
            id: id.to_string(),
            title: block_title(block),
            parent_type: tree.parent_type,
            parent_id: tree.parent_id,
            created_time: text("created_time"),
            last_edited_time: text("last_edited_time"),
        })
    }

    pub fn id(&self) -> &str {
        match self {
            Placed::Page(p) => &p.id,
            Placed::Other(t) => &t.id,
        }
    }
}

/// A rich-text array's plain text; `None` when it is empty.
fn plain_title(rt: Option<&Value>) -> Option<String> {
    let s: String = rt?
        .as_array()?
        .iter()
        .filter_map(|t| t.get("plain_text").and_then(Value::as_str))
        .collect();
    (!s.is_empty()).then_some(s)
}

/// A parent named in `tree` that the store has no row for yet, and
/// whether it is a database: the two are fetched from different
/// endpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AncestorListed {
    pub id: String,
    pub is_database: bool,
}

/// What the store already says of a user without asking Notion: a
/// people property's whole user object, or a comment's name for its
/// author.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownUser {
    pub name: String,
    /// The user object as a people property carries it; `None` when
    /// only a comment named them.
    pub payload: Option<String>,
}

/// One `tree` row as render reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    pub kind: Option<TreeKind>,
    pub title: Option<String>,
    pub parent_type: Option<String>,
    pub parent_id: Option<String>,
    pub created_time: Option<String>,
}

fn parent_id_of(p: &Value) -> Option<String> {
    p.get("page_id")
        .and_then(Value::as_str)
        .or_else(|| p.get("block_id").and_then(Value::as_str))
        .or_else(|| p.get("database_id").and_then(Value::as_str))
        .or_else(|| p.get("workspace").map(|_| "workspace"))
        .map(String::from)
}

/// One page's body for [`RawDb::store_body`].
///
/// `markdown` must already have had its attachment URLs reduced to
/// slots (`ingest::slots::rewrite`). Storing what the API returned
/// would make an unchanged page differ from itself on every run.
#[derive(Debug, Clone, Default)]
pub struct PageMarkdownUpsert {
    pub id: String,
    pub markdown: String,
    pub truncated: bool,
    /// JSON array of block ids the response could not inline.
    pub unresolved_block_ids: Option<String>,
}

/// One anchor for [`RawDb::store_anchor`]: the block a comment hangs
/// off, and the text it hangs off of. Both `None` for a block Notion
/// no longer has.
#[derive(Debug, Clone, Default)]
pub struct CommentAnchorUpsert {
    pub id: String,
    pub page_id: Option<String>,
    pub block_type: Option<String>,
    pub plain_text: Option<String>,
}

/// One comment for [`RawDb::store_comments`].
#[derive(Debug, Clone, Default)]
pub struct CommentUpsert {
    pub id: String,
    pub discussion_id: Option<String>,
    pub parent_type: Option<String>,
    pub parent_id: Option<String>,
    pub page_id: Option<String>,
    pub created_time: Option<String>,
    pub last_edited_time: Option<String>,
    pub payload: String,
}

impl CommentUpsert {
    /// `None` for a comment with no id. `page_id` is the page the
    /// listing was asked for; the parent is the block or page it hangs
    /// off.
    pub fn from_object(c: &Value, page_id: &str) -> Option<Self> {
        let text = |key: &str| c.get(key).and_then(Value::as_str).map(String::from);
        let id = text("id")?;
        let parent = c.get("parent");
        let parent_id = parent.and_then(|p| {
            p.get("block_id")
                .and_then(Value::as_str)
                .or_else(|| p.get("page_id").and_then(Value::as_str))
                .map(String::from)
        });
        Some(Self {
            id,
            discussion_id: text("discussion_id"),
            parent_type: parent
                .and_then(|p| p.get("type"))
                .and_then(Value::as_str)
                .map(String::from),
            parent_id: parent_id.or_else(|| Some(page_id.to_string())),
            page_id: Some(page_id.to_string()),
            created_time: text("created_time"),
            last_edited_time: text("last_edited_time"),
            payload: c.to_string(),
        })
    }
}

/// A commented block the store names, and the page its comment is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchorListed {
    pub block_id: String,
    pub page_id: Option<String>,
}

/// One `notion_attachments` row as render reads it.
#[derive(Debug, Clone)]
pub struct AttachmentRow {
    pub id: String,
    pub page_id: String,
    pub ref_id: String,
    pub blake3: Option<String>,
}

impl RawDb {
    // ── what each table lists for the next ─────────────────────────────

    /// Every page with an object, at its `last_edited_time`: what a body
    /// and a comments listing are owed against. Pages that are not rows
    /// of a database come first, each kind newest first: a workspace's
    /// rows are mostly records another tool wrote, outnumber its pages
    /// many times over, and a run reaching them first left the pages
    /// people write for days.
    pub async fn pages_listed(&self) -> Result<Vec<Listed>> {
        let rows: Vec<(String, Option<String>)> = sql!(
            "notion.list_held_pages_by_edit_time",
            "SELECT id, last_edited_time FROM pages WHERE payload IS NOT NULL \
             ORDER BY coalesce(parent_type IN ('data_source_id', 'database_id'), 0), \
                      last_edited_time DESC, id"
        )
        .query_as()
        .fetch_all(self.pool())
        .await
        .context("list the pages")?;
        Ok(rows
            .into_iter()
            .map(|(id, edited)| Listed::new(id, edited))
            .collect())
    }

    /// Every page the store has in Notion's trash, at its
    /// `last_edited_time`: what the trash listing is expected to name.
    pub async fn pages_in_trash(&self) -> Result<Vec<Listed>> {
        let rows: Vec<(String, Option<String>)> = sql!(
            "notion.list_pages_in_trash",
            "SELECT id, last_edited_time FROM pages \
             WHERE in_trash = 1 AND payload IS NOT NULL ORDER BY id"
        )
        .query_as()
        .fetch_all(self.pool())
        .await
        .context("list the pages in the trash")?;
        Ok(rows
            .into_iter()
            .map(|(id, edited)| Listed::new(id, edited))
            .collect())
    }

    /// Every attachment a stored body names, at no version: its bytes
    /// only have to have landed once.
    pub async fn attachments_listed(&self) -> Result<Vec<Listed>> {
        let ids: Vec<String> = sql!(
            "notion.list_attachments",
            "SELECT id FROM notion_attachments ORDER BY id"
        )
        .query_scalar()
        .fetch_all(self.pool())
        .await
        .context("list the attachments")?;
        Ok(ids
            .into_iter()
            .map(|id| Listed::new(id, None::<String>))
            .collect())
    }

    /// Every block a stored comment hangs off, at no version.
    pub async fn anchors_listed(&self) -> Result<Vec<AnchorListed>> {
        let rows: Vec<(String, Option<String>)> = sql!(
            "notion.list_commented_blocks",
            "SELECT parent_id, MIN(page_id) FROM comments \
             WHERE parent_type = 'block_id' AND parent_id IS NOT NULL \
             GROUP BY parent_id ORDER BY parent_id"
        )
        .query_as()
        .fetch_all(self.pool())
        .await
        .context("list the commented blocks")?;
        Ok(rows
            .into_iter()
            .map(|(block_id, page_id)| AnchorListed { block_id, page_id })
            .collect())
    }

    /// Every user a page or a comment names, at no version: a page's
    /// `created_by` and `last_edited_by`, the people in its properties,
    /// and a comment's author. `json_tree` spells a key with an
    /// underscore quoted, so both spellings are asked for.
    pub async fn users_listed(&self) -> Result<Vec<Listed>> {
        let ids: Vec<String> = sql!(
            "notion.list_users_named_by_pages",
            "SELECT DISTINCT id FROM (\
                SELECT j.value AS id FROM pages p, json_tree(p.payload) j \
                WHERE p.payload IS NOT NULL AND j.key = 'id' AND j.type = 'text' \
                  AND (j.path IN ('$.created_by', '$.\"created_by\"', \
                                  '$.last_edited_by', '$.\"last_edited_by\"') \
                       OR j.path LIKE '$.properties.%people[%]') \
                UNION ALL \
                SELECT json_extract(c.payload, '$.created_by.id') AS id FROM comments c \
                WHERE c.payload IS NOT NULL) \
             WHERE id IS NOT NULL AND id <> '' ORDER BY id"
        )
        .query_scalar()
        .fetch_all(self.pool())
        .await
        .context("list the users the store names")?;
        Ok(ids
            .into_iter()
            .map(|id| Listed::new(id, None::<String>))
            .collect())
    }

    /// Every parent a `tree` row names, at no version: what the
    /// ancestry loop owes until each has a row of its own.
    pub async fn ancestors_listed(&self) -> Result<Vec<AncestorListed>> {
        let rows: Vec<(String, bool)> = sql!(
            "notion.list_ancestors_of_tree",
            "SELECT parent_id, MAX(parent_type IN ('data_source_id', 'database_id')) FROM tree \
             WHERE parent_type IN ('page_id', 'block_id', 'data_source_id', 'database_id') \
               AND parent_id IS NOT NULL \
             GROUP BY parent_id ORDER BY parent_id"
        )
        .query_as()
        .fetch_all(self.pool())
        .await
        .context("list the parents the tree names")?;
        Ok(rows
            .into_iter()
            .map(|(id, is_database)| AncestorListed { id, is_database })
            .collect())
    }

    /// Every database the tree places, with its title if it has one.
    pub async fn database_titles(&self) -> Result<HashMap<String, Option<String>>> {
        let rows: Vec<(String, Option<String>)> = sql!(
            "notion.list_database_titles",
            "SELECT id, title FROM tree WHERE kind = ?"
        )
        .query_as()
        .bind(TreeKind::Database.as_str())
        .fetch_all(self.pool())
        .await
        .context("list the databases the tree places")?;
        Ok(rows.into_iter().collect())
    }

    /// Every page with a `pages` row, its object fetched or not.
    pub async fn page_ids(&self) -> Result<HashSet<String>> {
        let ids: Vec<String> = sql!("notion.list_page_ids", "SELECT id FROM pages")
            .query_scalar()
            .fetch_all(self.pool())
            .await
            .context("list the page ids")?;
        Ok(ids.into_iter().collect())
    }

    /// Deletes every `tree` row, listed stamp and tree sidecar row, with
    /// its problem, whose id `keep` leaves out. Returns how many ids went.
    pub async fn delete_tree_rows_but(&self, keep: &HashSet<String>) -> Result<usize> {
        let ids: Vec<String> = sql!(
            "notion.list_ids_of_tree_and_listed_pages",
            "SELECT id FROM tree UNION SELECT id FROM listed_pages \
             UNION SELECT id FROM tree_bookkeeping"
        )
        .query_scalar()
        .fetch_all(self.pool())
        .await
        .context("list the ids the tree and the listed stamps hold")?;
        let gone: Vec<String> = ids.into_iter().filter(|id| !keep.contains(id)).collect();
        if gone.is_empty() {
            return Ok(0);
        }
        let mut tx = self.pool().begin().await?;
        let gone_json = serde_json::to_string(&gone)?;
        sql!(
            "notion.delete_tree_rows",
            "DELETE FROM tree WHERE id IN (SELECT value FROM json_each(?))"
        )
        .query()
        .bind(&gone_json)
        .execute(&mut *tx)
        .await
        .context("delete tree rows")?;
        sql!(
            "notion.delete_listed_page_stamps",
            "DELETE FROM listed_pages WHERE id IN (SELECT value FROM json_each(?))"
        )
        .query()
        .bind(&gone_json)
        .execute(&mut *tx)
        .await
        .context("delete listed stamps")?;
        for id in &gone {
            owed::delete_gone(&mut tx, TREE, id).await?;
        }
        tx.commit().await?;
        Ok(gone.len())
    }

    /// What asking for `ids` as pages left behind, once the tree shows
    /// they are not pages: the empty `pages` row a failed fetch seeds,
    /// its sidecar and its problem. A row with an object stays.
    pub async fn delete_page_stubs(&self, ids: &[&str]) -> Result<()> {
        let mut tx = self.pool().begin().await?;
        for id in ids {
            sql!(
                "notion.delete_page_stub",
                "DELETE FROM pages WHERE id = ? AND payload IS NULL"
            )
            .query()
            .bind(id)
            .execute(&mut *tx)
            .await
            .with_context(|| format!("delete the page stub {id}"))?;
            owed::delete_gone(&mut tx, PAGES, id).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Every user the stored pages and comments already name. A
    /// personal access token may read only its own user, so for anyone
    /// else this is all there is to know. A people property's object,
    /// which carries an address too, is preferred to a comment's name.
    pub async fn users_named_in_store(&self) -> Result<HashMap<String, KnownUser>> {
        let objects: Vec<(String, String, String)> = sql!(
            "notion.list_users_in_page_properties",
            "SELECT json_extract(j.value, '$.id'), json_extract(j.value, '$.name'), json(j.value) \
             FROM pages p, json_tree(p.payload, '$.properties') j \
             WHERE p.payload IS NOT NULL AND j.type = 'object' \
               AND json_extract(j.value, '$.object') = 'user' \
               AND json_extract(j.value, '$.id') IS NOT NULL \
               AND json_extract(j.value, '$.name') IS NOT NULL \
             ORDER BY 1, 3"
        )
        .query_as()
        .fetch_all(self.pool())
        .await
        .context("read the users people properties carry")?;
        let commenters: Vec<(String, String)> = sql!(
            "notion.list_users_in_comments",
            "SELECT json_extract(payload, '$.created_by.id'), \
                    json_extract(payload, '$.display_name.resolved_name') \
             FROM comments WHERE payload IS NOT NULL \
               AND json_extract(payload, '$.created_by.id') IS NOT NULL \
               AND json_extract(payload, '$.display_name.resolved_name') <> '' \
             ORDER BY 1, 2"
        )
        .query_as()
        .fetch_all(self.pool())
        .await
        .context("read the names comments give their authors")?;
        let mut out: HashMap<String, KnownUser> = HashMap::new();
        for (id, name, payload) in objects {
            out.entry(id).or_insert(KnownUser {
                name,
                payload: Some(payload),
            });
        }
        for (id, name) in commenters {
            out.entry(id).or_insert(KnownUser {
                name,
                payload: None,
            });
        }
        Ok(out)
    }

    /// The pages the stored bodies of `page_ids` link, as a child or a
    /// mention, in the order the bodies name them, each once.
    pub async fn pages_linked_from(&self, page_ids: &[String]) -> Result<Vec<String>> {
        let mut out: Vec<String> = Vec::new();
        for chunk in page_ids.chunks(datalib_etl::bulk::SQL_CHUNK) {
            let mut placeholders = String::new();
            datalib_etl::bulk::push_placeholder_list(&mut placeholders, chunk.len());
            // Audited: the IN-list is a `?,?,?` run sized from the chunk and
            // every id is bound.
            let sql = Sql::dynamic(
                sql_id!("notion.read_markdown_of_pages"),
                format!(
                    "SELECT id, markdown FROM page_markdown \
                 WHERE markdown IS NOT NULL AND id IN ({placeholders})"
                ),
            );
            let mut q = sql.query_as::<(String, String)>();
            for id in chunk {
                q = q.bind(id);
            }
            let mut bodies: HashMap<String, String> = q
                .fetch_all(self.pool())
                .await
                .context("read the stored bodies for their links")?
                .into_iter()
                .collect();
            for id in chunk {
                let Some(md) = bodies.remove(id) else {
                    continue;
                };
                let body = super::markdown::parse(&serde_json::json!({ "markdown": md }));
                for linked in body.linked_pages {
                    if !out.contains(&linked) {
                        out.push(linked);
                    }
                }
            }
        }
        Ok(out)
    }

    /// Each page of `ids` at the stamp roots mode's search listed it at;
    /// one it has not listed at no version.
    pub async fn listed_stamps(&self, ids: &[String]) -> Result<Vec<Listed>> {
        let mut stamps: HashMap<String, Option<String>> = HashMap::new();
        for chunk in ids.chunks(datalib_etl::bulk::SQL_CHUNK) {
            let mut placeholders = String::new();
            datalib_etl::bulk::push_placeholder_list(&mut placeholders, chunk.len());
            // Audited: the IN-list is a `?,?,?` run sized from the chunk and
            // every id is bound.
            let sql = Sql::dynamic(
                sql_id!("notion.read_listed_page_stamps"),
                format!(
                    "SELECT id, last_edited_time FROM listed_pages WHERE id IN ({placeholders})"
                ),
            );
            let mut q = sql.query_as::<(String, Option<String>)>();
            for id in chunk {
                q = q.bind(id);
            }
            stamps.extend(
                q.fetch_all(self.pool())
                    .await
                    .context("read the listed stamps")?,
            );
        }
        Ok(ids
            .iter()
            .map(|id| Listed::new(id.clone(), stamps.get(id).cloned().flatten()))
            .collect())
    }

    /// The bytes the CAS holds for a slot under any page, by their
    /// hash: a file's bytes never change, so one landed under one page
    /// is not fetched for another.
    pub async fn blake3_of_slot(&self, slot: &str) -> Result<Option<String>> {
        sql!(
            "notion.find_blake3_of_slot",
            "SELECT blake3 FROM notion_attachments \
             WHERE ref_id = ? AND blake3 IS NOT NULL LIMIT 1"
        )
        .query_scalar()
        .bind(slot)
        .fetch_optional(self.pool())
        .await
        .context("look a slot up in the attachment edges")
    }

    /// Whether the CAS holds bytes for `ref_id` under any page.
    pub async fn blob_exists(&self, ref_id: &str) -> Result<bool> {
        Ok(self.blake3_of_slot(ref_id).await?.is_some())
    }

    // ── writes, in the transaction the caller holds ────────────────────

    /// Each page object, held at its `last_edited_time`, and its row in
    /// `tree`.
    pub async fn store_pages(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        rows: &[PageUpsert],
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        for r in rows {
            sql!("notion.upsert_page", "INSERT INTO pages (id, parent_type, parent_id, in_trash, created_time, last_edited_time, url, payload)
                 VALUES (?, ?, ?, ?, ?, ?, ?, jsonb(?))
                 ON CONFLICT(id) DO UPDATE SET
                    parent_type = excluded.parent_type,
                    parent_id = excluded.parent_id,
                    in_trash = excluded.in_trash,
                    created_time = excluded.created_time,
                    last_edited_time = excluded.last_edited_time,
                    url = excluded.url,
                    payload = excluded.payload").query()
            .bind(&r.id)
            .bind(&r.parent_type)
            .bind(&r.parent_id)
            .bind(r.in_trash as i64)
            .bind(&r.created_time)
            .bind(&r.last_edited_time)
            .bind(&r.url)
            .bind(&r.payload)
            .execute(&mut **tx)
            .await
            .with_context(|| format!("upsert page {}", r.id))?;
            owed::hold(tx, PAGES, &r.id, r.last_edited_time.as_deref(), now).await?;
            // Audited: a constant filter, the id bound.
            Sql::dynamic(
                sql_id!("notion.place_page_in_tree"),
                tree_rows_of_pages_sql("p.id = ?"),
            )
            .query()
            .bind(&r.id)
            .execute(&mut **tx)
            .await
            .with_context(|| format!("place page {} in the tree", r.id))?;
            owed::hold(tx, TREE, &r.id, None, now).await?;
        }
        Ok(())
    }

    /// A page that left the trash and that Notion no longer shows: this
    /// stops the trash pass asking after it. The payload stays the object
    /// as Notion last returned it, in the trash.
    pub async fn no_longer_in_trash(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        id: &str,
    ) -> Result<()> {
        sql!(
            "notion.mark_page_out_of_trash",
            "UPDATE pages SET in_trash = 0 WHERE id = ?"
        )
        .query()
        .bind(id)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("take page {id} out of the trash"))?;
        Ok(())
    }

    /// Page objects roots mode listed, from the search or a database's
    /// rows: each one's place in `tree`, and the stamp it was listed at
    /// in `listed_pages`.
    pub async fn store_listed_pages(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        rows: &[PageUpsert],
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        for r in rows {
            TREE_ROW_OF_LISTED_PAGE_SQL
                .query()
                .bind(&r.id)
                .bind(&r.payload)
                .bind(&r.parent_type)
                .bind(&r.parent_id)
                .bind(&r.created_time)
                .execute(&mut **tx)
                .await
                .with_context(|| format!("place listed page {} in the tree", r.id))?;
            owed::hold(tx, TREE, &r.id, None, now).await?;
            list_stamp(tx, &r.id, r.last_edited_time.as_deref()).await?;
        }
        Ok(())
    }

    /// Databases and blocks a page sits under, held at no version.
    pub async fn store_tree(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        rows: &[TreeUpsert],
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        for r in rows {
            // Audited: `TREE_UPDATE` is a constant; every value is bound.
            Sql::dynamic(
                sql_id!("notion.upsert_tree_row"),
                format!(
                "INSERT INTO tree (id, kind, title, parent_type, parent_id) VALUES (?, ?, ?, ?, ?) \
                 ON CONFLICT(id) DO UPDATE SET {TREE_UPDATE}"
            ),
            )
            .query()
            .bind(&r.id)
            .bind(r.kind.as_str())
            .bind(&r.title)
            .bind(&r.parent_type)
            .bind(&r.parent_id)
            .execute(&mut **tx)
            .await
            .with_context(|| format!("place {} in the tree", r.id))?;
            owed::hold(tx, TREE, &r.id, None, now).await?;
        }
        Ok(())
    }

    /// What blocks placed: each page an `unmirrored_page`, unless the
    /// store holds it, listed at its stamp; each database and block as
    /// [`Self::store_tree`] writes it.
    pub async fn store_placed(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        placed: &[Placed],
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        let mut others: Vec<TreeUpsert> = Vec::new();
        for p in placed {
            let p = match p {
                Placed::Page(p) => p,
                Placed::Other(t) => {
                    others.push(t.clone());
                    continue;
                }
            };
            TREE_ROW_OF_PLACED_PAGE_SQL
                .query()
                .bind(&p.id)
                .bind(&p.title)
                .bind(&p.parent_type)
                .bind(&p.parent_id)
                .bind(&p.created_time)
                .execute(&mut **tx)
                .await
                .with_context(|| format!("place page {} in the tree", p.id))?;
            owed::hold(tx, TREE, &p.id, None, now).await?;
            list_stamp(tx, &p.id, p.last_edited_time.as_deref()).await?;
        }
        self.store_tree(tx, &others, now).await
    }

    /// A body, and the attachment edges for the slots it names: an edge
    /// is listed by the body, and its bytes are what the attachment loop
    /// owes. A `complete` body's edges are the slots it names and no
    /// other; one with a subtree missing may be missing a link too, so
    /// its old edges stand.
    pub async fn store_body(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        body: &PageMarkdownUpsert,
        slots: &[String],
        complete: bool,
    ) -> Result<()> {
        sql!(
            "notion.upsert_page_markdown",
            "INSERT INTO page_markdown (id, markdown, truncated, unresolved_block_ids)
             VALUES (?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
                markdown = excluded.markdown,
                truncated = excluded.truncated,
                unresolved_block_ids = excluded.unresolved_block_ids"
        )
        .query()
        .bind(&body.id)
        .bind(&body.markdown)
        .bind(body.truncated as i64)
        .bind(&body.unresolved_block_ids)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("upsert page_markdown {}", body.id))?;
        let remote = super::schema_raw::remote_urls(&body.markdown);
        datalib_etl::remote_media::list::<super::schema_raw::NotionRemoteMediaRow>(
            tx, &body.id, &remote, complete,
        )
        .await?;
        let mut keep: HashSet<String> = HashSet::new();
        for slot in slots {
            let id = NotionAttachmentRow::pk_recipe(&body.id, slot);
            sql!("notion.insert_attachment_edge", "INSERT INTO notion_attachments (id, page_id, ref_id, blake3) VALUES (?, ?, ?, NULL)
                 ON CONFLICT(id) DO NOTHING").query()
            .bind(&id)
            .bind(&body.id)
            .bind(slot)
            .execute(&mut **tx)
            .await
            .with_context(|| format!("list attachment {id}"))?;
            sql!(
                "notion.insert_attachment_sidecar",
                "INSERT INTO notion_attachments_bookkeeping (id, attempt_count) VALUES (?, 0)
                 ON CONFLICT(id) DO NOTHING"
            )
            .query()
            .bind(&id)
            .execute(&mut **tx)
            .await
            .with_context(|| format!("list attachment {id} in its sidecar"))?;
            keep.insert(id);
        }
        if complete {
            let by = NotionAttachmentRow::OWNED_BY;
            datalib_etl::prune::prune_scope_in_tx(
                tx,
                ATTACHMENTS,
                Scope::by(by.index, &[(by.column, &body.id)]),
                &keep,
            )
            .await?;
        }
        Ok(())
    }

    /// `page id → its document` of each page with media the store does not
    /// hold.
    pub async fn remote_media_documents(&self, source_id: &str) -> Result<HashMap<String, String>> {
        let rows: Vec<(String, Option<String>)> = sql!(
            "notion.remote_media.list_unheld_pages",
            "SELECT DISTINCT t.id, t.created_time
               FROM notion_remote_media r JOIN tree t ON t.id = r.page_id
              WHERE r.blake3 IS NULL"
        )
        .query_as()
        .fetch_all(self.pool())
        .await
        .context("list the pages of the remote media not held")?;
        Ok(rows
            .into_iter()
            .map(|(id, created)| {
                let uuid = super::ids::page(source_id, &id, created.as_deref()).uuid;
                (id, uuid)
            })
            .collect())
    }

    /// An edge's bytes landed in the CAS under `blake3`.
    pub async fn store_blob(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        edge_id: &str,
        blake3: &str,
    ) -> Result<()> {
        sql!(
            "notion.set_attachment_blake3",
            "UPDATE notion_attachments SET blake3 = ? WHERE id = ?"
        )
        .query()
        .bind(blake3)
        .bind(edge_id)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("record the bytes of {edge_id}"))?;
        Ok(())
    }

    /// Upstream no longer serves the file: the edge goes.
    pub async fn delete_attachment_edge(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        edge_id: &str,
    ) -> Result<()> {
        sql!(
            "notion.delete_attachment_edge",
            "DELETE FROM notion_attachments WHERE id = ?"
        )
        .query()
        .bind(edge_id)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("delete attachment {edge_id}"))?;
        Ok(())
    }

    /// A page's comments, listed whole: the page's `page_comments` row,
    /// each comment, and the deletion of the page's stored comments the
    /// listing did not return.
    pub async fn store_comments(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        page_id: &str,
        rows: &[CommentUpsert],
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        sql!(
            "notion.insert_page_comments_row",
            "INSERT OR IGNORE INTO page_comments (id) VALUES (?)"
        )
        .query()
        .bind(page_id)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("list the comments of {page_id}"))?;
        upsert_comments_in_tx(tx, rows, now).await?;
        let keep: HashSet<String> = rows.iter().map(|r| r.id.clone()).collect();
        let gone = datalib_etl::prune::prune_scope_in_tx(
            tx,
            COMMENTS,
            Scope::by(COMMENTS_BY_PAGE, &[("page_id", page_id)]),
            &keep,
        )
        .await?;
        if !gone.is_empty() {
            tracing::info!(
                event = "notion_comments_pruned",
                page = %page_id,
                removed = gone.len(),
                "these comments are gone from the page Notion just listed whole",
            );
        }
        Ok(())
    }

    pub async fn store_anchor(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        row: &CommentAnchorUpsert,
    ) -> Result<()> {
        sql!(
            "notion.upsert_comment_anchor",
            "INSERT INTO comment_anchors (id, page_id, block_type, plain_text)
             VALUES (?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
                page_id = excluded.page_id,
                block_type = excluded.block_type,
                plain_text = excluded.plain_text"
        )
        .query()
        .bind(&row.id)
        .bind(&row.page_id)
        .bind(&row.block_type)
        .bind(&row.plain_text)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("upsert comment anchor {}", row.id))?;
        Ok(())
    }

    /// A user as Notion describes it, or an id-only row for one Notion
    /// no longer has.
    pub async fn store_user(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        id: &str,
        name: Option<&str>,
        payload: Option<&str>,
    ) -> Result<()> {
        sql!(
            "notion.upsert_user",
            "INSERT INTO users (id, name, payload) VALUES (?, ?, jsonb(?))
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                payload = excluded.payload"
        )
        .query()
        .bind(id)
        .bind(name)
        .bind(payload)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("upsert user {id}"))?;
        Ok(())
    }

    /// `/users/me` as Notion answered it this run.
    pub async fn store_self_identity(&self, me: &Value) -> Result<()> {
        sql!(
            "notion.upsert_self_identity",
            "INSERT INTO self_identity (id, payload) VALUES ('me', jsonb(?))
             ON CONFLICT(id) DO UPDATE SET payload = excluded.payload"
        )
        .query()
        .bind(me.to_string())
        .execute(self.pool())
        .await
        .context("upsert self_identity")?;
        Ok(())
    }

    // ── what render reads ──────────────────────────────────────────────

    pub async fn load_self_identity(&self) -> Result<Option<Value>> {
        let payload: Option<String> = sql!(
            "notion.load_self_identity",
            "SELECT json(payload) FROM self_identity WHERE id = 'me'"
        )
        .query_scalar()
        .fetch_optional(self.pool())
        .await
        .context("select self_identity")?
        .flatten();
        Ok(payload.and_then(|p| serde_json::from_str(&p).ok()))
    }

    pub async fn load_pages(&self) -> Result<Vec<Value>> {
        dr::load_payloads(self.pool(), PAGES).await
    }

    /// Every stored page body, as `(page_id, markdown)`.
    pub async fn load_page_markdown(&self) -> Result<Vec<(String, String)>> {
        sql!(
            "notion.load_page_markdown",
            "SELECT id, markdown FROM page_markdown WHERE markdown IS NOT NULL ORDER BY id"
        )
        .query_as()
        .fetch_all(self.pool())
        .await
        .context("select page_markdown")
    }

    pub async fn load_comments(&self) -> Result<Vec<(Value, Option<String>)>> {
        let rows = sql!("notion.load_comments", "SELECT json(payload) AS payload, page_id FROM comments WHERE payload IS NOT NULL ORDER BY id").query()
        .fetch_all(self.pool())
        .await
        .context("select comments")?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let payload: String = r.try_get("payload").context("comments payload")?;
            let page_id: Option<String> = r.try_get("page_id").context("comments page_id")?;
            let v = serde_json::from_str::<Value>(&payload)
                .with_context(|| format!("comment on {page_id:?}: the payload does not parse"))?;
            out.push((v, page_id));
        }
        Ok(out)
    }

    /// Every page that has a payload, by id: the render units a full
    /// render renders, read without a payload.
    pub async fn list_page_ids(&self) -> Result<Vec<String>> {
        sql!(
            "notion.list_held_page_ids",
            "SELECT id FROM pages WHERE payload IS NOT NULL ORDER BY id"
        )
        .query_scalar()
        .fetch_all(self.pool())
        .await
        .context("select page ids")
    }

    /// The pages `ids` names, each whole; an id no page holds is absent.
    pub async fn load_pages_in(&self, ids: &[String]) -> Result<Vec<Value>> {
        let rows = dr::load_payloads_with_id_in(self.pool(), PAGES, ids).await?;
        Ok(rows.into_iter().map(|(_, page)| page).collect())
    }

    /// The pages whose payload names one of `users` as its creator or
    /// last editor: what a user's new name re-renders. Each page's
    /// payload is read here, in SQL, and none is returned.
    pub async fn pages_authored_by(&self, users: &[String]) -> Result<Vec<String>> {
        sql!(
            "notion.list_pages_authored_by_users",
            "SELECT id FROM pages \
              WHERE payload IS NOT NULL \
                AND (json_extract(payload, '$.created_by.id') IN (SELECT value FROM json_each(?1)) \
                  OR json_extract(payload, '$.last_edited_by.id') IN (SELECT value FROM json_each(?1))) \
              ORDER BY id"
        )
        .query_scalar()
        .bind(serde_json::to_string(users)?)
        .fetch_all(self.pool())
        .await
        .context("select the pages users wrote")
    }

    /// The bodies of the pages `ids` names, as `(page_id, markdown)`.
    pub async fn load_page_markdown_in(&self, ids: &[String]) -> Result<Vec<(String, String)>> {
        sql!(
            "notion.load_page_markdown_of_pages",
            "SELECT id, markdown FROM page_markdown \
              WHERE id IN (SELECT value FROM json_each(?1)) AND markdown IS NOT NULL ORDER BY id"
        )
        .query_as()
        .bind(serde_json::to_string(ids)?)
        .fetch_all(self.pool())
        .await
        .context("select a page of page_markdown")
    }

    /// What says which thread a comment is in and what it hangs off, for
    /// every comment that has a payload, without the payload.
    pub async fn load_comment_keys(&self) -> Result<Vec<CommentKey>> {
        type Row = (String, Option<String>, Option<String>, Option<String>);
        let rows: Vec<Row> = sql!(
            "notion.list_comment_keys",
            "SELECT id, discussion_id, page_id, \
                    CASE WHEN parent_type = 'block_id' THEN parent_id END \
               FROM comments WHERE payload IS NOT NULL ORDER BY id"
        )
        .query_as()
        .fetch_all(self.pool())
        .await
        .context("select comment keys")?;
        Ok(rows
            .into_iter()
            .map(|(id, discussion_id, page_id, parent_block)| CommentKey {
                id,
                discussion_id: discussion_id.filter(|d| !d.is_empty()),
                page_id,
                parent_block,
            })
            .collect())
    }

    /// The comments `ids` names, each whole, by id.
    pub async fn load_comments_in(&self, ids: &[String]) -> Result<Vec<(String, Value)>> {
        dr::load_payloads_with_id_in(self.pool(), COMMENTS, ids).await
    }

    /// `(user_id, display name)` for every user we resolved.
    pub async fn load_user_names(&self) -> Result<HashMap<String, String>> {
        let rows: Vec<(String, String)> = sql!(
            "notion.load_user_names",
            "SELECT id, name FROM users WHERE name IS NOT NULL"
        )
        .query_as()
        .fetch_all(self.pool())
        .await
        .context("select user names")?;
        Ok(rows.into_iter().collect())
    }

    /// `(user_id, email)` for every user Notion gave an address for: a
    /// person, whose `person.email` the users endpoint returns when the
    /// integration may read it.
    pub async fn load_user_emails(&self) -> Result<HashMap<String, String>> {
        let rows: Vec<(String, String)> = sql!(
            "notion.load_user_payloads",
            "SELECT id, json(payload) FROM users WHERE payload IS NOT NULL"
        )
        .query_as()
        .fetch_all(self.pool())
        .await
        .context("select user payloads")?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, payload)| {
                let v: Value = serde_json::from_str(&payload).ok()?;
                let email = v.get("person")?.get("email")?.as_str()?;
                Some((id, email.to_string()))
            })
            .collect())
    }

    /// Every `tree` row, by id.
    pub async fn load_tree(&self) -> Result<HashMap<String, TreeRow>> {
        type Raw = (
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let rows: Vec<Raw> = sql!(
            "notion.load_tree",
            "SELECT id, kind, title, parent_type, parent_id, created_time FROM tree"
        )
        .query_as()
        .fetch_all(self.pool())
        .await
        .context("select tree")?;
        Ok(rows
            .into_iter()
            .map(|(id, kind, title, parent_type, parent_id, created_time)| {
                let row = TreeRow {
                    kind: TreeKind::parse(&kind),
                    title,
                    parent_type,
                    parent_id,
                    created_time,
                };
                (id, row)
            })
            .collect())
    }

    /// `(block_id, anchor text)` for every block a comment hangs off.
    pub async fn load_comment_anchors(&self) -> Result<HashMap<String, String>> {
        let rows: Vec<(String, String)> = sql!(
            "notion.load_comment_anchors",
            "SELECT id, plain_text FROM comment_anchors \
             WHERE plain_text IS NOT NULL AND plain_text <> ''"
        )
        .query_as()
        .fetch_all(self.pool())
        .await
        .context("select comment anchors")?;
        Ok(rows.into_iter().collect())
    }

    /// Every `notion_attachments` row, bytes fetched or not: a page
    /// declares them all, so the fetch landing re-renders it.
    pub async fn load_attachments(&self) -> Result<Vec<AttachmentRow>> {
        let rows = sql!(
            "notion.load_attachments",
            "SELECT id, page_id, ref_id, blake3 FROM notion_attachments ORDER BY page_id, ref_id"
        )
        .query()
        .fetch_all(self.pool())
        .await
        .context("select notion_attachments for render")?;
        Ok(rows
            .into_iter()
            .map(|r| AttachmentRow {
                id: r.try_get("id").unwrap_or_default(),
                page_id: r.try_get("page_id").unwrap_or_default(),
                ref_id: r.try_get("ref_id").unwrap_or_default(),
                blake3: r.try_get("blake3").ok().flatten(),
            })
            .collect())
    }
}

/// A comment as a render plans by it: its thread, the page it was
/// listed under and the block it hangs off, if it hangs off one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentKey {
    pub id: String,
    pub discussion_id: Option<String>,
    pub page_id: Option<String>,
    pub parent_block: Option<String>,
}

/// The stamp a listing saw page `id` at, in `listed_pages`.
async fn list_stamp(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
    last_edited_time: Option<&str>,
) -> Result<()> {
    sql!(
        "notion.upsert_listed_page_stamp",
        "INSERT INTO listed_pages (id, last_edited_time) VALUES (?, ?) \
         ON CONFLICT(id) DO UPDATE SET last_edited_time = excluded.last_edited_time"
    )
    .query()
    .bind(id)
    .bind(last_edited_time)
    .execute(&mut **tx)
    .await
    .with_context(|| format!("list page {id}"))?;
    Ok(())
}

async fn upsert_comments_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    rows: &[CommentUpsert],
    now: &IsoOffsetTimestamp,
) -> Result<()> {
    for r in rows {
        sql!("notion.upsert_comment", "INSERT INTO comments (id, discussion_id, parent_type, parent_id, page_id, created_time, last_edited_time, payload)
             VALUES (?, ?, ?, ?, ?, ?, ?, jsonb(?))
             ON CONFLICT(id) DO UPDATE SET
                discussion_id = excluded.discussion_id,
                parent_type = excluded.parent_type,
                parent_id = excluded.parent_id,
                page_id = excluded.page_id,
                created_time = excluded.created_time,
                last_edited_time = excluded.last_edited_time,
                payload = excluded.payload").query()
        .bind(&r.id)
        .bind(&r.discussion_id)
        .bind(&r.parent_type)
        .bind(&r.parent_id)
        .bind(&r.page_id)
        .bind(&r.created_time)
        .bind(&r.last_edited_time)
        .bind(&r.payload)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("upsert comment {}", r.id))?;
        dr::record_object_attempt(tx, COMMENTS, &r.id, None, now).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::schema_raw::{PAGE_COMMENTS, PAGE_MARKDOWN};
    use serde_json::json;

    use datalib_sql::test_sql;

    fn now() -> IsoOffsetTimestamp {
        datalib_time::parse_strict("2369-04-15T00:00:00+00:00").unwrap()
    }

    fn page(id: &str, edited: &str, payload: Value) -> PageUpsert {
        PageUpsert {
            id: id.into(),
            last_edited_time: Some(edited.into()),
            payload: payload.to_string(),
            ..Default::default()
        }
    }

    async fn open(dir: &tempfile::TempDir) -> RawDb {
        RawDb::open(&dir.path().join("x.doltlite_db"))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn open_creates_file_and_tables() {
        let dir = tempfile::tempdir().unwrap();
        let db_file = dir.path().join("notion-api.doltlite_db");
        let db = RawDb::open(&db_file).await.unwrap();
        assert!(db_file.exists());
        assert!(db.load_pages().await.unwrap().is_empty());
    }

    /// A page is listed at its `last_edited_time`, and its body and its
    /// comments listing are owed until held at that same stamp.
    #[tokio::test]
    async fn a_stored_page_lists_its_body_and_its_comments() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir).await;
        let mut tx = db.pool().begin().await.unwrap();
        db.store_pages(
            &mut tx,
            &[page("p1", "2026-05-21T19:37:00.000Z", json!({"id": "p1"}))],
            &now(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let listed = db.pages_listed().await.unwrap();
        assert_eq!(
            listed,
            [Listed::new("p1", Some("2026-05-21T19:37:00.000Z"))]
        );
        assert_eq!(
            owed::owed(db.pool(), PAGE_MARKDOWN, listed.clone())
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            owed::owed(db.pool(), PAGE_COMMENTS, listed.clone())
                .await
                .unwrap()
                .len(),
            1
        );
        let mut tx = db.pool().begin().await.unwrap();
        db.store_body(
            &mut tx,
            &PageMarkdownUpsert {
                id: "p1".into(),
                markdown: "# hi\n".into(),
                ..Default::default()
            },
            &[],
            true,
        )
        .await
        .unwrap();
        owed::hold(
            &mut tx,
            PAGE_MARKDOWN,
            "p1",
            Some("2026-05-21T19:37:00.000Z"),
            &now(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert!(owed::owed(db.pool(), PAGE_MARKDOWN, listed)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(db.load_pages().await.unwrap()[0]["id"], "p1");
    }

    /// The users a store names: a page's author and last editor, the
    /// people in its properties, and a comment's author, each once.
    #[tokio::test]
    async fn the_users_listed_are_those_pages_and_comments_name() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir).await;
        let mut tx = db.pool().begin().await.unwrap();
        db.store_pages(
            &mut tx,
            &[page(
                "p1",
                "2026-05-21T19:37:00.000Z",
                json!({
                    "id": "p1",
                    "created_by": {"object": "user", "id": "picard"},
                    "last_edited_by": {"object": "user", "id": "riker"},
                    "properties": {
                        "Crew": {"type": "people", "people": [
                            {"object": "user", "id": "data"}, {"object": "user", "id": "picard"}]},
                        "Ship": {"type": "rich_text", "rich_text": [{"plain_text": "id"}]},
                        "Relation": {"type": "relation", "relation": [{"id": "not-a-user"}]},
                    },
                }),
            )],
            &now(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        db.store_comments(
            &mut tx,
            "p1",
            &[CommentUpsert {
                id: "c1".into(),
                page_id: Some("p1".into()),
                payload: json!({"id": "c1", "created_by": {"object": "user", "id": "worf"}})
                    .to_string(),
                ..Default::default()
            }],
            &now(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let users: Vec<String> = db
            .users_listed()
            .await
            .unwrap()
            .into_iter()
            .map(|l| l.key)
            .collect();
        assert_eq!(users, ["data", "picard", "riker", "worf"]);
    }

    /// A body lists the attachments it names and prunes the edges of
    /// slots it no longer links; one with a subtree missing prunes
    /// nothing.
    #[tokio::test]
    async fn a_body_lists_its_attachments() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir).await;
        let a = "https://prod-files-secure.s3.us-west-2.amazonaws.com/ws/a.png";
        let b = "https://prod-files-secure.s3.us-west-2.amazonaws.com/ws/b.png";
        let body = |md: &str| PageMarkdownUpsert {
            id: "p1".into(),
            markdown: md.into(),
            ..Default::default()
        };
        let slots = |s: &[&str]| s.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let edges = |db: &RawDb| {
            let pool = db.pool().clone();
            async move {
                test_sql!("SELECT ref_id FROM notion_attachments ORDER BY ref_id")
                    .query_scalar::<String>()
                    .fetch_all(&pool)
                    .await
                    .unwrap()
            }
        };
        let mut tx = db.pool().begin().await.unwrap();
        db.store_body(&mut tx, &body("![a](a) ![b](b)"), &slots(&[a, b]), true)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(edges(&db).await, [a, b]);
        assert_eq!(
            owed::owed(
                db.pool(),
                ATTACHMENTS,
                db.attachments_listed().await.unwrap()
            )
            .await
            .unwrap()
            .len(),
            2,
            "listed, not held"
        );

        let mut tx = db.pool().begin().await.unwrap();
        db.store_body(&mut tx, &body("![a](a)"), &slots(&[a]), false)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            edges(&db).await,
            [a, b],
            "an incomplete body prunes nothing"
        );

        let mut tx = db.pool().begin().await.unwrap();
        db.store_body(&mut tx, &body("![a](a)"), &slots(&[a]), true)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(edges(&db).await, [a]);
    }

    /// A body lists the remote media it loads, not its uploads or an
    /// image inside code, and drops one it no longer loads only when the
    /// body is whole.
    #[tokio::test]
    async fn a_body_lists_the_remote_media_it_loads() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir).await;
        let slot = "https://prod-files-secure.s3.us-west-2.amazonaws.com/ws/a.png";
        let (shield, warp) = (
            "https://cdn.example/shield.png",
            "https://cdn.example/warp.mp4",
        );
        let body = |md: String| PageMarkdownUpsert {
            id: "p1".into(),
            markdown: md,
            ..Default::default()
        };
        let edges = |db: &RawDb| {
            let pool = db.pool().clone();
            async move {
                test_sql!("SELECT url FROM notion_remote_media ORDER BY url")
                    .query_scalar::<String>()
                    .fetch_all(&pool)
                    .await
                    .unwrap()
            }
        };
        let store = |md: String, complete: bool| {
            let db = db.clone();
            async move {
                let mut tx = db.pool().begin().await.unwrap();
                db.store_body(&mut tx, &body(md), &[], complete)
                    .await
                    .unwrap();
                tx.commit().await.unwrap();
            }
        };
        store(
            format!(
                "![a]({slot}) ![shield]({shield})\n<video src=\"{warp}\"></video>\n\
                 `![not](https://cdn.example/code.png)`"
            ),
            true,
        )
        .await;
        assert_eq!(edges(&db).await, [shield, warp]);

        store(format!("![shield]({shield})"), false).await;
        assert_eq!(
            edges(&db).await,
            [shield, warp],
            "an incomplete body drops nothing"
        );
        store(format!("![shield]({shield})"), true).await;
        assert_eq!(edges(&db).await, [shield]);
    }

    /// A page's comments listed whole replace what the store had for
    /// that page, and the listing is one row the loop holds.
    #[tokio::test]
    async fn comments_listed_whole_replace_the_pages_stored_ones() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir).await;
        let c = |id: &str| CommentUpsert {
            id: id.into(),
            page_id: Some("p1".into()),
            payload: json!({"id": id}).to_string(),
            ..Default::default()
        };
        let mut tx = db.pool().begin().await.unwrap();
        db.store_comments(&mut tx, "p1", &[c("c1"), c("c2")], &now())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(db.load_comments().await.unwrap().len(), 2);
        let mut tx = db.pool().begin().await.unwrap();
        db.store_comments(&mut tx, "p1", &[c("c2")], &now())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let left = db.load_comments().await.unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].0["id"], "c2");
        let listed: Vec<String> = test_sql!("SELECT id FROM page_comments")
            .query_scalar()
            .fetch_all(db.pool())
            .await
            .unwrap();
        assert_eq!(listed, ["p1"]);
    }

    #[tokio::test]
    async fn payload_is_stored_as_jsonb_blob() {
        // After upserting via `jsonb(?)`, the stored payload column
        // should be a BLOB (jsonb's binary representation), not TEXT.
        // Guards against silently falling back to plain JSON text when
        // someone unwraps the `jsonb()` call from an INSERT.
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir).await;
        let mut tx = db.pool().begin().await.unwrap();
        db.store_pages(
            &mut tx,
            &[page(
                "p1",
                "2026-01-01T00:00:00Z",
                json!({"a": [1, 2, 3], "b": "hi"}),
            )],
            &now(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let t: String = test_sql!("SELECT typeof(payload) FROM pages WHERE id='p1'")
            .query_scalar()
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(t, "blob", "payload should be JSONB-encoded BLOB");
    }

    #[test]
    fn db_path_for_places_db_inside_directory() {
        let p = std::path::Path::new("/tmp/raw/notion-api");
        assert_eq!(
            db_path_for(p),
            std::path::PathBuf::from("/tmp/raw/notion-api/entities.doltlite_db")
        );
        let p2 = std::path::Path::new("/tmp/raw/notion-api/entities.doltlite_db");
        assert_eq!(db_path_for(p2), p2);
    }
}
