//! One document's problems, read from the stores of its own source's
//! steps by index: what the banner above a document shows. Every other
//! step's stores are left closed, so opening a document costs what its
//! problems are, not what the library holds.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_problems::{ProblemRow, ScopeKind, Stage};
use datalib_sql::{sql, Sql};
use datalib_store_meta::StoreKind;
use sqlx::sqlite::SqlitePool;

use super::{holds, last_read, open_store, steps_of_group, store_files, Holds};

/// What [`of_document`] found.
#[derive(Debug, Default)]
pub struct OfDocument {
    /// Newest change first, at most [`MAX_ROWS`].
    pub rows: Vec<ProblemRow>,
    /// Why a store could not be read.
    pub unread: Vec<String>,
    /// Stores in another shape than this build reads.
    pub other_shape: Vec<PathBuf>,
    /// Steps writing their doltlite stores now, which were not opened:
    /// their rows are what this process last read of them, if it did.
    pub held_back: Vec<String>,
}

/// The most rows one document's banner carries.
pub const MAX_ROWS: usize = 10_000;

/// The problems of the document `markdown_uuid`, whose rows are `items`
/// and whose source is `source_id`: the rows about the document itself,
/// and the entity rows about one of its items. A download's problem names
/// only its raw record, and reaches an item through a render store's
/// `entity_items` (as [`super::link`] does for every step's). Only the
/// stores of `source_id`'s own steps are opened; a doltlite store of a
/// step in `writing` is not opened at all.
pub async fn of_document(
    data_root: &Path,
    source_id: &str,
    markdown_uuid: &str,
    items: &[String],
    writing: &BTreeSet<String>,
) -> OfDocument {
    let mut out = OfDocument::default();
    let wanted: HashSet<&str> = items.iter().map(String::as_str).collect();
    let mut held: Vec<ProblemRow> = Vec::new();
    let mut linked: HashMap<String, String> = HashMap::new();
    let mut open: Vec<(PathBuf, SqlitePool, StoreKind)> = Vec::new();
    for step in steps_of_group(data_root, source_id) {
        let step_writing = writing.contains(&step);
        for (file, plain) in store_files(data_root, &step) {
            if step_writing && !plain {
                if !out.held_back.contains(&step) {
                    out.held_back.push(step.clone());
                }
                if let Some(last) = last_read(&file) {
                    linked.extend(
                        last.items
                            .into_iter()
                            .filter(|(_, item)| wanted.contains(item.as_str())),
                    );
                    held.extend(last.rows);
                }
                continue;
            }
            let pool = match open_store(&file, plain).await {
                Ok(pool) => pool,
                Err(e) => {
                    out.unread.push(format!("{e:#}"));
                    continue;
                }
            };
            match holds(&pool, &file).await {
                Ok(Holds::Problems(kind)) => open.push((file, pool, kind)),
                Ok(Holds::Nothing) => pool.close().await,
                Ok(Holds::OtherShape) => {
                    out.other_shape.push(file);
                    pool.close().await;
                }
                Err(e) => {
                    out.unread.push(format!("read {}: {e:#}", file.display()));
                    pool.close().await;
                }
            }
        }
    }
    for (file, pool, kind) in &open {
        if *kind == StoreKind::Render {
            match entity_items_of(pool, file, items).await {
                Ok(found) => linked.extend(found),
                Err(e) => out.unread.push(format!("read {}: {e:#}", file.display())),
            }
        }
    }
    let keys: Vec<&String> = linked.keys().collect();
    let keys = serde_json::to_string(&keys).expect("strings encode");
    let items_json = serde_json::to_string(items).expect("strings encode");
    let mut rows: Vec<ProblemRow> = held
        .into_iter()
        .filter(|r| is_about(r, markdown_uuid, &wanted, &linked))
        .collect();
    for (file, pool, kind) in open {
        let read = rows_of(&pool, &file, kind, markdown_uuid, &items_json, &keys).await;
        pool.close().await;
        match read {
            Ok(found) => rows.extend(found),
            Err(e) => out.unread.push(format!("read {}: {e:#}", file.display())),
        }
    }
    for row in &mut rows {
        if row.item_uuid.is_none() && is_linkable(row) && row.source_id == source_id {
            row.item_uuid = linked.get(&row.scope_key).cloned();
        }
    }
    rows.retain(|r| is_about(r, markdown_uuid, &wanted, &linked));
    rows.sort_by(|a, b| {
        b.changed_at_utc
            .cmp(&a.changed_at_utc)
            .then_with(|| a.problem_uuid.cmp(&b.problem_uuid))
    });
    rows.dedup_by(|a, b| a.problem_uuid == b.problem_uuid);
    rows.truncate(MAX_ROWS);
    out.rows = rows;
    out
}

/// A download's problem that names only its raw record.
fn is_linkable(row: &ProblemRow) -> bool {
    row.stage == Stage::Fetch && row.scope_kind == ScopeKind::Entity
}

/// Whether `row` is on the document's banner: it is about the document,
/// or about one of its items, by the item it names or the raw record
/// that item was rendered from.
fn is_about(
    row: &ProblemRow,
    markdown_uuid: &str,
    items: &HashSet<&str>,
    linked: &HashMap<String, String>,
) -> bool {
    match row.scope_kind {
        ScopeKind::Markdown => row.scope_key == markdown_uuid,
        ScopeKind::Entity => match &row.item_uuid {
            Some(item) => items.contains(item.as_str()),
            None => is_linkable(row) && linked.contains_key(&row.scope_key),
        },
    }
}

/// Which raw record each of `items` was rendered from, where a download
/// had a problem with that record.
async fn entity_items_of(
    pool: &SqlitePool,
    file: &Path,
    items: &[String],
) -> Result<Vec<(String, String)>> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    require_index(pool, file, ENTITY_ITEMS_BY_ITEM).await?;
    sql!(
        "step_problems.list_entity_items_of_items",
        "SELECT entity_key, item_uuid FROM entity_items INDEXED BY entity_items_by_item \
         WHERE item_uuid IN (SELECT value FROM json_each(?))"
    )
    .query_as()
    .bind(serde_json::to_string(items)?)
    .fetch_all(pool)
    .await
    .context("read which records the document's items are")
}

/// The rows of one store that may be about the document. A store a step
/// keeps of its own is looked up by `problems_by_scope`: the document's
/// own rows, and the entity rows of the raw records `keys` names. A
/// step's own `problems.sqlite` has no index, and it alone can hold an
/// entity row naming its item (a `problem` line may carry one), so it is
/// read in one statement over the whole file.
async fn rows_of(
    pool: &SqlitePool,
    file: &Path,
    kind: StoreKind,
    markdown_uuid: &str,
    items: &str,
    keys: &str,
) -> Result<Vec<ProblemRow>> {
    let rows = if kind == StoreKind::StepProblems {
        sql!(
            "step_problems.list_problems_about_document_in_step_file",
            "SELECT * FROM problems \
             WHERE (scope_kind = ? AND scope_key = ?) \
                OR (scope_kind = ? AND (item_uuid IN (SELECT value FROM json_each(?)) \
                                     OR scope_key IN (SELECT value FROM json_each(?))))"
        )
        .query()
        .bind(ScopeKind::Markdown.as_str())
        .bind(markdown_uuid)
        .bind(ScopeKind::Entity.as_str())
        .bind(items)
        .bind(keys)
        .fetch_all(pool)
        .await?
    } else {
        require_index(pool, file, datalib_problems::BY_SCOPE_INDEX).await?;
        let mut rows = DOCUMENT_ROWS
            .query()
            .bind(ScopeKind::Markdown.as_str())
            .bind(markdown_uuid)
            .fetch_all(pool)
            .await?;
        if keys != "[]" {
            rows.extend(
                RECORD_ROWS
                    .query()
                    .bind(ScopeKind::Entity.as_str())
                    .bind(keys)
                    .fetch_all(pool)
                    .await?,
            );
        }
        rows
    };
    rows.iter().map(ProblemRow::from_row).collect()
}

/// The render store's lookup of a row's raw records
/// (`datalib_etl_render::indexed_markdown`'s lookup indexes).
const ENTITY_ITEMS_BY_ITEM: &str = "entity_items_by_item";

/// A store's last seal holds the index `name`, which a statement here
/// names. One sealed by an older build may not: the prepare pass adds it
/// when the app next starts.
async fn require_index(pool: &SqlitePool, file: &Path, name: &str) -> Result<()> {
    if super::has_schema_object(pool, "index", name).await? {
        return Ok(());
    }
    anyhow::bail!(
        "{} has no {name} index at its last seal; the app adds it when it next starts",
        file.display()
    )
}

const DOCUMENT_ROWS: Sql = sql!(
    "step_problems.list_problems_of_document",
    "SELECT * FROM problems INDEXED BY problems_by_scope WHERE scope_kind = ? AND scope_key = ?"
);

const RECORD_ROWS: Sql = sql!(
    "step_problems.list_problems_of_records",
    "SELECT * FROM problems INDEXED BY problems_by_scope \
     WHERE scope_kind = ? AND scope_key IN (SELECT value FROM json_each(?))"
);
