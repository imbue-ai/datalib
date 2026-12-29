//! `DoltRepo` — production [`IndexRepo`](crate::repo::IndexRepo) backed
//! by a `sqlx::SqlitePool` against the grid index on disk. Every request
//! reads inside one read transaction, so it sees one state of the index
//! (`docs/dev/search.md` §"What a search reads").

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use sqlx::sqlite::SqlitePool;
use sqlx::Row;

use crate::at_node::Arms;
use crate::db::{among_rows, build_where, matching_sql, vals_holding, ChatMeta, Matched};
use crate::group::{
    group_sql, like_pattern, values_sql, where_within, GroupCount, Grouping, Within, MAX_GROUPS,
    MAX_VALUES,
};
use crate::keys::{self, Reads, Values};
use crate::kind_columns::RowValue;
use crate::places::{self, Key, Place, PlacesPage};
use crate::query::{parse_query, FilterTerm, ParsedQuery};
use crate::repo::{
    DocRow, DocumentProblem, DocumentStore, EdgeRowOut, IndexRepo, Listing, MapDocRow, MatchingRows,
};
use crate::search::{AboveNode, SearchRow};
use crate::sort::{default_order, order_by, Sort, SortBy};
use datalib_contact_schema::{ContactKind, NormalizedContact, Seen};
use datalib_core::repo::RepoError;
use datalib_handle::{Handle, HandleKind};
use datalib_pin::open_plain_readers;
use datalib_query::table::{Column, SearchTable};
use datalib_schema::datalib_nodes::{DatalibNode, DatalibNodeColumn};
use datalib_schema::edges::EdgeRow;
use datalib_schema::problem_nodes::ProblemNodeRow;
use datalib_sql::{sql, sql_id, Sql};

/// The rows of one document, by the index the grid's document lookups
/// use, with the source each is from.
/// The most rows one document's banner carries.
const MAX_DOCUMENT_PROBLEMS: i64 = 10_000;

/// A document's problems, errors first, then the last changed.
const DOCUMENT_PROBLEMS_SQL: Sql = sql!(
    "unified_grid_and_search_index.list_problems_of_document",
    "SELECT n.uuid, p.severity, p.code, n.name, n.parent_uuid, n.created_at \
       FROM datalib_nodes n INDEXED BY nodes_by_document \
       CROSS JOIN problem_nodes p INDEXED BY sqlite_autoindex_problem_nodes_1 ON p.uuid = n.uuid \
      WHERE n.document_uuid = ?1 \
      ORDER BY p.severity = ?2 DESC, n.modified_at_utc DESC, n.uuid LIMIT ?3"
);

/// SQLite/doltlite-backed implementation of [`IndexRepo`].
pub struct DoltRepo {
    /// The grid index: `datalib_nodes`, `documents`, `edges`. The
    /// `unified_grid_and_search_index` step is its only writer, and this handle cannot be
    /// a second one: it is opened `read_only`, and only once the file
    /// exists — a root that has never synced has none, and a reader must
    /// not be the thing that creates it. Filled on first use and kept: a
    /// table the step commits later is there in the next transaction.
    pool: tokio::sync::Mutex<Option<Reader>>,
    db_path: PathBuf,
}

/// How many requests read the index at once. A page asks for a dozen things
/// together, and while one slow grouping held the only connection the rest
/// waited for it; more than this only fight over the same cores and disk.
const READS_AT_ONCE: u32 = 4;

/// The pool of read-only connections and the grid index file they
/// opened, by inode. A file rebuilt — a reset, an index in a new shape —
/// is a new file under the old name, and a connection reads the old one
/// until it is noticed.
struct Reader {
    pool: SqlitePool,
    grid: u64,
}

/// One request's read of the index: a transaction on a read-only
/// connection of its own, so every query in it sees the same commit. Dropping it
/// ends the transaction.
struct At {
    tx: sqlx::Transaction<'static, sqlx::Sqlite>,
    commit: String,
    datalib_nodes: &'static str,
    edges: &'static str,
}

/// The rows `uuids` name, in that order, read inside `at`'s snapshot; one
/// the snapshot lacks is left out.
async fn rows_in(at: &mut At, uuids: &[String]) -> Result<Vec<SearchRow>, RepoError> {
    // Audited: the table name is a literal; the uuids are bound.
    let rows = Sql::dynamic(
        sql_id!("unified_grid_and_search_index.read_rows_by_uuid"),
        format!(
            "SELECT {} FROM {} WHERE uuid IN (SELECT value FROM json_each(?))",
            search_row_select(),
            at.datalib_nodes
        ),
    )
    .query()
    .bind(json_array(uuids)?)
    .fetch_all(&mut *at.tx)
    .await
    .map_err(|e| RepoError::Internal(e.to_string()))?;
    let mut by_uuid: std::collections::HashMap<String, SearchRow> = rows
        .iter()
        .map(|r| search_row_from(r).map(|row| (row.uuid.clone(), row)))
        .collect::<Result<_, _>>()?;
    name_in_previews(at, by_uuid.values_mut()).await?;
    add_contact_handles(at, by_uuid.values_mut()).await?;
    add_subject_people(at, by_uuid.values_mut()).await?;
    add_what_problems_have(at, &mut by_uuid).await?;
    let docs: Vec<String> = by_uuid.values().filter_map(document_above).collect();
    let documents = at.documents_as_nodes(&docs).await?;
    let starts: BTreeSet<String> = by_uuid.values().map(above_start).collect();
    let starts: Vec<String> = starts.into_iter().collect();
    let above = at.nodes_above(&starts).await?;
    for row in by_uuid.values_mut() {
        row.above = above.get(&above_start(row)).cloned().unwrap_or_default();
        row.above
            .extend(document_above(row).and_then(|d| documents.get(&d).cloned()));
        row.above_uuid = row.above.last().map(|n| n.uuid.clone());
    }
    Ok(uuids.iter().filter_map(|u| by_uuid.remove(u)).collect())
}

/// A problem's own row gets its severity, its code and the step that found
/// it, which are in `problem_nodes` (`crate::kind_columns`). Its words are
/// its name, the whole message: the index keeps no others for a node in no
/// document.
async fn add_what_problems_have(
    at: &mut At,
    rows: &mut std::collections::HashMap<String, SearchRow>,
) -> Result<(), RepoError> {
    let problems: Vec<String> = rows
        .values()
        .filter(|r| r.kind == datalib_etl_render::kinds::PROBLEM.label())
        .map(|r| r.uuid.clone())
        .collect();
    if problems.is_empty() {
        return Ok(());
    }
    let read: Vec<ProblemNodeRow> = sql!(
        "unified_grid_and_search_index.read_problem_nodes",
        "SELECT * FROM problem_nodes INDEXED BY sqlite_autoindex_problem_nodes_1 \
         WHERE uuid IN (SELECT value FROM json_each(?))"
    )
    .query_as()
    .bind(json_array(&problems)?)
    .fetch_all(&mut *at.tx)
    .await
    .map_err(|e| RepoError::Internal(format!("read what problems have: {e}")))?;
    for p in read {
        if let Some(row) = rows.get_mut(&p.uuid) {
            row.severity = Some(p.severity);
            row.code = Some(p.code);
            row.step_id = Some(p.step_id);
            row.snippet = row.name.clone().unwrap_or_default();
        }
    }
    Ok(())
}

/// Where the walk up to a row's [`SearchRow::above`] starts: its
/// document, or the row itself where it is in none (a folder, a channel).
fn above_start(row: &SearchRow) -> String {
    row.document_uuid
        .clone()
        .unwrap_or_else(|| row.uuid.clone())
}

/// The document a row is inside, which ends its [`SearchRow::above`];
/// `None` for a document's own row and a row in no document.
fn document_above(row: &SearchRow) -> Option<String> {
    row.document_uuid.clone().filter(|d| *d != row.uuid)
}

/// The nodes above each node of the JSON array `?1`, each with the node it
/// is above, nearest last. Each step up is one read of the table's key.
const NODES_ABOVE_SQL: Sql = sql!(
    "unified_grid_and_search_index.read_nodes_above",
    "WITH RECURSIVE up(start, uuid, depth) AS ( \
         SELECT s.value, n.parent_uuid, 1 FROM json_each(?1) s \
         JOIN datalib_nodes n INDEXED BY sqlite_autoindex_datalib_nodes_1 ON n.uuid = s.value \
         WHERE n.parent_uuid IS NOT NULL \
         UNION ALL \
         SELECT up.start, n.parent_uuid, up.depth + 1 FROM up \
         JOIN datalib_nodes n INDEXED BY sqlite_autoindex_datalib_nodes_1 ON n.uuid = up.uuid \
         WHERE n.parent_uuid IS NOT NULL AND up.depth < 64) \
     SELECT up.start, n.uuid, n.name, n.kind, n.search_key FROM up \
     JOIN datalib_nodes n INDEXED BY sqlite_autoindex_datalib_nodes_1 ON n.uuid = up.uuid \
     ORDER BY up.start, up.depth DESC"
);

/// Each card holding one of the handles in the JSON array `?1`.
pub const PEOPLE_SQL: Sql = sql!(
    "unified_grid_and_search_index.list_people_by_handles",
    "\
    SELECT h.handle, r.record_id, r.source_id, r.contact_json \
      FROM contact_record_handles h INDEXED BY contact_record_handles_by_handle \
      JOIN contact_records r ON r.record_id = h.record_id \
     WHERE h.handle IN (SELECT value FROM json_each(?1)) \
     ORDER BY h.handle, h.record_id"
);

/// Each record writing a number with no country code that ends in one of
/// the last digits in the JSON array `?1`, as [`PEOPLE_SQL`] reads a
/// record, its `handle` the number's digits.
pub const SAME_DIGITS_SQL: Sql = sql!(
    "unified_grid_and_search_index.list_people_with_same_last_digits",
    "\
    WITH written AS MATERIALIZED ( \
      SELECT record_id, digits FROM contact_record_numbers \
        INDEXED BY contact_record_numbers_by_last_digits \
       WHERE substr(digits, -7) IN (SELECT value FROM json_each(?1))) \
    SELECT w.digits AS handle, r.record_id, r.source_id, r.contact_json \
      FROM written w \
      JOIN contact_records r ON r.record_id = w.record_id \
     ORDER BY w.digits, w.record_id"
);

/// Every full number a card holds, a row was written by or a row names
/// that ends in one of the last digits in the JSON array `?1`.
pub const FULL_NUMBERS_SQL: Sql = sql!(
    "unified_grid_and_search_index.list_full_numbers_by_last_digits",
    "\
    SELECT handle FROM contact_record_handles \
      INDEXED BY contact_record_handles_by_last_digits \
     WHERE substr(handle, 1, 4) = 'tel:' \
       AND substr(handle, -7) IN (SELECT value FROM json_each(?1)) \
    UNION \
    SELECT author_handle FROM datalib_nodes INDEXED BY nodes_by_author_last_digits \
     WHERE substr(author_handle, 1, 4) = 'tel:' \
       AND substr(author_handle, -7) IN (SELECT value FROM json_each(?1)) \
    UNION \
    SELECT handle FROM row_people INDEXED BY row_people_by_last_digits \
     WHERE substr(handle, 1, 4) = 'tel:' \
       AND substr(handle, -7) IN (SELECT value FROM json_each(?1)) \
     ORDER BY handle"
);

/// The record of each contact's own page in the JSON array `?1`, by the
/// page's id: a card's page is its document.
pub const CONTACT_PAGES_SQL: Sql = sql!(
    "unified_grid_and_search_index.list_people_of_contact_pages",
    "\
    SELECT r.document_uuid AS handle, r.record_id, r.source_id, r.contact_json \
      FROM contact_records r INDEXED BY sqlite_autoindex_contact_records_1 \
     WHERE r.document_uuid IN (SELECT value FROM json_each(?1))"
);

/// How many rows of each source showed each handle in the JSON array
/// `?1` under each name: the rows it wrote, by their author columns, apart
/// from those that name it otherwise, by their people.
pub const SHOWN_SQL: Sql = sql!(
    "unified_grid_and_search_index.count_names_shown_by_handle",
    "\
    SELECT author_handle, source_id, nullif(trim(author), '') AS shown_as, 1 AS wrote, \
           count(*) AS n \
      FROM datalib_nodes INDEXED BY nodes_by_author \
     WHERE author_handle IN (SELECT value FROM json_each(?1)) \
     GROUP BY author_handle, source_id, shown_as \
    UNION ALL \
    SELECT p.handle, s.source_id, p.name, 0 AS wrote, count(*) AS n \
      FROM row_people p INDEXED BY row_people_by_handle \
      JOIN row_sources s ON s.row_id = p.row_id \
     WHERE p.handle IN (SELECT value FROM json_each(?1)) \
     GROUP BY p.handle, s.source_id, p.name"
);

/// Every source's account handles.
pub const ACCOUNTS_SQL: Sql = sql!(
    "unified_grid_and_search_index.list_account_handles",
    "SELECT handle, source_id FROM account_handles"
);

/// How many rows each handle in the JSON array `?1` wrote in each source
/// in `?2`, and its newest: the one count of what someone wrote, which
/// `from:` finds too.
pub const AUTHORED_SQL: Sql = sql!(
    "unified_grid_and_search_index.count_rows_by_author",
    "\
    SELECT author_handle, source_id, count(*) AS n, MAX(created_at_utc) AS last_at \
      FROM datalib_nodes INDEXED BY nodes_by_author \
     WHERE author_handle IN (SELECT value FROM json_each(?1)) \
       AND source_id IN (SELECT value FROM json_each(?2)) \
     GROUP BY author_handle, source_id"
);

/// How many rows each handle wrote under each name, and its newest: what
/// the contacts list counts and sorts by, read from the author index.
pub const AUTHORS_SQL: Sql = sql!(
    "unified_grid_and_search_index.count_rows_by_every_author",
    "\
    SELECT author_handle, author, count(*) AS n, MAX(created_at_utc) AS last_at \
      FROM datalib_nodes INDEXED BY nodes_by_author \
     WHERE author_handle > '' \
     GROUP BY author_handle, author"
);

/// A node inside a document is under what its document is under: the
/// table of descendants holds only nodes outside documents.
const ANCESTORS_SQL: Sql = sql!(
    "unified_grid_and_search_index.list_ancestors",
    "SELECT n.uuid, d.ancestor_uuid \
       FROM datalib_nodes n INDEXED BY sqlite_autoindex_datalib_nodes_1 \
       JOIN node_descendants d INDEXED BY node_descendants_by_node \
         ON d.node_uuid = COALESCE(n.document_uuid, n.uuid) \
      WHERE n.uuid IN (SELECT value FROM json_each(?))"
);

/// Every handle the sources name, with the one of its names that sorts
/// first: who the index knows, whether they wrote anything or not.
pub const NAMED_SQL: Sql = sql!(
    "unified_grid_and_search_index.list_named_handles",
    "SELECT handle, MIN(name) FROM names GROUP BY handle"
);

#[derive(sqlx::FromRow)]
struct PersonRecord {
    handle: String,
    record_id: i64,
    source_id: String,
    contact_json: String,
}

fn json_array(values: &[String]) -> Result<String, RepoError> {
    serde_json::to_string(values)
        .map_err(|e| RepoError::Internal(format!("encode a set of values: {e}")))
}

/// Each row's preview with the people its record names by handle alone
/// (`Handle::in_text`) called what their cards call them.
async fn name_in_previews<'r>(
    at: &mut At,
    rows: impl Iterator<Item = &'r mut SearchRow>,
) -> Result<(), RepoError> {
    let rows: Vec<&mut SearchRow> = rows
        .filter(|r| r.snippet.contains(datalib_handle::IN_TEXT))
        .collect();
    let mut asked: Vec<(String, String)> = Vec::new();
    for row in &rows {
        datalib_handle::name_in_text(&row.snippet, |h| {
            asked.push((h.as_str().to_string(), row.source_id.clone()));
            String::new()
        });
    }
    if asked.is_empty() {
        return Ok(());
    }
    asked.sort();
    asked.dedup();
    let asked = serde_json::to_string(&asked)
        .map_err(|e| RepoError::Internal(format!("encode the handles in previews: {e}")))?;
    let named: Vec<(String, String, String)> = sql!(
        "unified_grid_and_search_index.list_names_on_cards",
        "SELECT handle, source_id, name FROM ( \
           SELECT j.value ->> 0 AS handle, j.value ->> 1 AS source_id, \
                  (SELECT r.name FROM contact_record_handles h \
                     INDEXED BY contact_record_handles_by_handle \
                     JOIN contact_records r ON r.record_id = h.record_id \
                    WHERE h.handle = j.value ->> 0 AND r.name IS NOT NULL \
                    ORDER BY r.source_id != j.value ->> 1, r.record_id LIMIT 1) AS name \
             FROM json_each(?) j) \
         WHERE name IS NOT NULL"
    )
    .query_as()
    .bind(asked)
    .fetch_all(&mut *at.tx)
    .await
    .map_err(|e| RepoError::Internal(format!("read the names on cards: {e}")))?;
    let named: std::collections::HashMap<(&str, &str), &str> = named
        .iter()
        .map(|(handle, source, name)| ((handle.as_str(), source.as_str()), name.as_str()))
        .collect();
    for row in rows {
        let source = row.source_id.as_str();
        row.snippet = datalib_handle::name_in_text(&row.snippet, |h| {
            let name = named.get(&(h.as_str(), source));
            name.map_or(h.value(), |name| name).to_string()
        });
    }
    Ok(())
}

/// A conversation's own row, where the conversation is named by its
/// people, gets them ([`named_after`]).
async fn add_subject_people<'r>(
    at: &mut At,
    rows: impl Iterator<Item = &'r mut SearchRow>,
) -> Result<(), RepoError> {
    let mut by_doc: std::collections::HashMap<String, Vec<&'r mut SearchRow>> =
        std::collections::HashMap::new();
    for row in rows.filter(|r| r.contact.is_none() && r.is_document) {
        by_doc.entry(row.uuid.clone()).or_default().push(row);
    }
    let docs: Vec<&str> = by_doc.keys().map(String::as_str).collect();
    for (doc, named) in named_after(at, &docs).await? {
        for row in by_doc.get_mut(&doc).into_iter().flatten() {
            row.subject_people = named.clone();
        }
    }
    Ok(())
}

/// Who each of `docs` is named after, where it is a conversation named by
/// its people: read from its own row's `subject` terms, with the name it
/// knows each handle by and how much they wrote, the most active first.
/// A document named by nothing has no entry.
async fn named_after(
    at: &mut At,
    docs: &[&str],
) -> Result<std::collections::HashMap<String, Vec<crate::search::SubjectPerson>>, RepoError> {
    let mut people: std::collections::HashMap<String, Vec<crate::search::SubjectPerson>> =
        std::collections::HashMap::new();
    if docs.is_empty() {
        return Ok(people);
    }
    let wanted = serde_json::to_string(docs)
        .map_err(|e| RepoError::Internal(format!("encode documents: {e}")))?;
    let found: Vec<(String, String, Option<String>, Option<i64>)> = match sql!(
        "unified_grid_and_search_index.list_subject_people",
        // A document's own row has the document's uuid, and its members
        // are its people. One with no handle is known by the name shown,
        // which is then its value rather than a name beside it.
        "SELECT g.uuid, coalesce(p.handle, p.name) AS person, \
                MAX(p.name) FILTER (WHERE p.handle IS NOT NULL), \
                (SELECT count(*) FROM datalib_nodes a INDEXED BY nodes_by_author \
                  WHERE a.author_handle = p.handle \
                    AND a.source_id = g.source_id AND a.document_uuid = g.uuid) \
           FROM datalib_nodes g \
           JOIN row_people p INDEXED BY row_people_by_row ON p.row_id = g.rowid \
          WHERE g.uuid IN (SELECT value FROM json_each(?2)) AND p.role = ?1 \
          GROUP BY g.uuid, person"
    )
    .query_as()
    .bind(datalib_schema::row_people::PersonRole::Subject.as_str())
    .bind(wanted)
    .fetch_all(&mut *at.tx)
    .await
    {
        Ok(found) => found,
        Err(e) => return Err(RepoError::Internal(format!("read subject people: {e}"))),
    };
    for (doc, value, name, items) in found {
        people
            .entry(doc)
            .or_default()
            .push(crate::search::SubjectPerson {
                value,
                name,
                items: items.unwrap_or(0),
            });
    }
    for named in people.values_mut() {
        named.sort_by(|a, b| b.items.cmp(&a.items).then_with(|| a.value.cmp(&b.value)));
    }
    Ok(people)
}

/// A card's own row, the row of a document `contact_records` holds a
/// record for, gets the contact its name says and every handle the record
/// holds, so the Contact cell can be a chip by any of them, and its page
/// where that contact is a person.
async fn add_contact_handles<'r>(
    at: &mut At,
    rows: impl Iterator<Item = &'r mut SearchRow>,
) -> Result<(), RepoError> {
    let mut contacts: std::collections::HashMap<String, Vec<&'r mut SearchRow>> =
        std::collections::HashMap::new();
    for row in rows.filter(|r| r.is_document) {
        if let Some(doc) = row.document_uuid.clone() {
            contacts.entry(doc).or_default().push(row);
        }
    }
    if contacts.is_empty() {
        return Ok(());
    }
    let docs: Vec<&String> = contacts.keys().collect();
    let wanted = serde_json::to_string(&docs)
        .map_err(|e| RepoError::Internal(format!("encode documents: {e}")))?;
    let read: Vec<(String, String, Option<String>)> = match sql!(
        "unified_grid_and_search_index.list_contact_kinds_and_handles",
        "SELECT r.document_uuid, r.contact_json ->> '$.kind', h.handle \
           FROM contact_records r INDEXED BY sqlite_autoindex_contact_records_1 \
           LEFT JOIN contact_record_handles h ON h.record_id = r.record_id \
          WHERE r.document_uuid IN (SELECT value FROM json_each(?)) \
          ORDER BY r.document_uuid, h.handle"
    )
    .query_as()
    .bind(wanted)
    .fetch_all(&mut *at.tx)
    .await
    {
        Ok(read) => read,
        Err(e) => return Err(RepoError::Internal(format!("read contact handles: {e}"))),
    };
    for (doc, kind, handle) in read {
        let person = ContactKind::parse(&kind) == Some(ContactKind::Person);
        for row in contacts.get_mut(&doc).into_iter().flatten() {
            row.contact = row.name.clone();
            row.contact_handles.extend(handle.clone());
            if person && row.uuid == doc {
                row.contact_page = Some(doc.clone());
            }
        }
    }
    Ok(())
}

/// The `datalib_nodes` columns every [`SearchRow`] is built from. One
/// constant because every read of a search's rows selects exactly the
/// same set through [`search_row_from`]; two hand-kept lists drifted for
/// as long as they existed.
const SEARCH_ROW_COLUMNS: &[DatalibNodeColumn] = {
    use DatalibNodeColumn as G;
    &[
        G::Uuid,
        G::Provider,
        G::Kind,
        G::SourceLabel,
        G::CreatedAt,
        G::ModifiedAt,
        G::TouchedAt,
        G::IsDocument,
        G::Author,
        G::AuthorHandle,
        G::Email,
        G::Phone,
        G::Name,
        G::DocumentUuid,
        G::Preview,
        G::SourceUrl,
        G::UpstreamId,
        G::UpstreamEntityKind,
        G::SourceId,
        G::SizeBytes,
        G::ItemCount,
        G::DeletedUpstreamAtUtc,
        G::Image,
        G::DiffStatus,
        G::DiffChangedColumns,
    ]
};

fn search_row_select() -> String {
    let read = |c: &DatalibNodeColumn| format!("{} AS {}", c.value_sql(), c.as_str());
    let columns: Vec<String> = SEARCH_ROW_COLUMNS.iter().map(read).collect();
    columns.join(", ")
}

/// Whether the index a search walks holds `column`, so that an answer made
/// of it reads no row of the table: each index that a value many rows share
/// starts holds these.
fn in_the_index_walked(column: DatalibNodeColumn) -> bool {
    use DatalibNodeColumn as G;
    matches!(
        column,
        G::TouchedAtUtc | G::IsDocument | G::Uuid | G::SourceId | G::Kind
    )
}

/// The rows `where_sql` keeps, found first and then read by row id, so that
/// the reads are in the table's own order: in the order of the index that
/// found the rows, each is a page from somewhere else. For a search that has
/// to read them; off an index alone, finding them is enough.
fn read_in_the_tables_order(where_sql: String) -> String {
    if where_sql.is_empty() {
        return where_sql;
    }
    format!(" WHERE rowid IN (SELECT rowid FROM datalib_nodes{where_sql})")
}

/// What `ordered_uuids` runs, with its parameters: the uuids as one JSON
/// array, since a wide search keeps a million rows and the driver hands
/// rows over one at a time.
pub fn listing_sql(q: &ParsedQuery, sort: &[Sort], within: &[Within]) -> (String, Vec<String>) {
    let (mut where_sql, params) = where_within(q, within);
    let read_off_the_index = sort.iter().all(|s| match s.by {
        SortBy::Rank => true,
        SortBy::Column(c) => in_the_index_walked(DatalibNode::sorts_by(c)),
        SortBy::OfKind(_) => false,
    });
    if !read_off_the_index {
        where_sql = read_in_the_tables_order(where_sql);
    }
    let order = order_by(sort).unwrap_or_else(default_order::<DatalibNode>);
    (
        format!(
            "SELECT json_group_array(uuid) FROM \
             (SELECT uuid FROM datalib_nodes{where_sql} ORDER BY {order})"
        ),
        params,
    )
}

/// What `group_counts` runs, with its parameters, where the kind's own
/// table cannot answer ([`crate::kind_columns::groups_off_the_kinds_table`]).
pub fn groups_sql(
    q: &ParsedQuery,
    by: &[RowValue<DatalibNodeColumn>],
    among: Option<&[String]>,
) -> (String, Vec<String>) {
    let (mut where_sql, mut params) = where_within(q, &[]);
    if let Some(uuids) = among {
        let joiner = if where_sql.is_empty() {
            " WHERE"
        } else {
            " AND"
        };
        where_sql = format!("{where_sql}{joiner} uuid IN (SELECT value FROM json_each(?))");
        params.push(serde_json::Value::from(uuids.to_vec()).to_string());
    }
    let read_off_the_index = among.is_none()
        && by.iter().all(|v| match v {
            RowValue::Column(c) => in_the_index_walked(*c),
            RowValue::OfKind(_) => false,
        });
    if !read_off_the_index {
        where_sql = read_in_the_tables_order(where_sql);
    }
    (group_sql("datalib_nodes", &where_sql, by), params)
}

fn search_row_from(r: &sqlx::sqlite::SqliteRow) -> Result<SearchRow, sqlx::Error> {
    use DatalibNodeColumn as G;
    let kind: String = r.try_get(G::Kind.as_str())?;
    let author: String = r.try_get(G::Author.as_str())?;
    let provider: Option<String> = r.try_get(G::Provider.as_str())?;
    Ok(SearchRow {
        uuid: r.try_get(G::Uuid.as_str())?,
        document_uuid: r.try_get::<Option<String>, _>("document_uuid")?,
        snippet: r.try_get(G::Preview.as_str())?,
        quoted_inside: false,
        sender: author.clone(),
        created_at: r.try_get::<Option<String>, _>("created_at")?,
        modified_at: r.try_get::<Option<String>, _>("modified_at")?,
        touched_at: r.try_get::<Option<String>, _>("touched_at")?,
        is_document: r.try_get::<bool, _>(G::IsDocument.as_str())?,
        name: r.try_get::<Option<String>, _>(G::Name.as_str())?,
        above: Vec::new(),
        above_uuid: None,
        above_ref: Vec::new(),
        source: r.try_get(G::SourceLabel.as_str())?,
        provider: provider.clone().unwrap_or_default(),
        source_ref: None,
        source_id: r
            .try_get::<Option<String>, _>("source_id")?
            .unwrap_or_default(),
        kind,
        author,
        author_handle: r.try_get::<Option<String>, _>(G::AuthorHandle.as_str())?,
        author_ref: None,
        contact: None,
        email: r.try_get::<Option<String>, _>(G::Email.as_str())?,
        phone: r.try_get::<Option<String>, _>(G::Phone.as_str())?,
        contact_handles: Vec::new(),
        contact_page: None,
        contact_ref: None,
        subject_people: Vec::new(),
        name_ref: Vec::new(),
        author_term: None,
        source_url: r.try_get(G::SourceUrl.as_str())?,
        upstream_id: r.try_get(G::UpstreamId.as_str())?,
        upstream_entity_kind: r.try_get(G::UpstreamEntityKind.as_str())?,
        size_bytes: r.try_get::<Option<i64>, _>("size_bytes")?,
        item_count: r.try_get::<Option<i64>, _>("item_count")?,
        deleted_upstream_at_utc: r.try_get(G::DeletedUpstreamAtUtc.as_str())?,
        diff_status: r.try_get::<Option<String>, _>("diff_status")?,
        diff_changed_columns: r.try_get::<Option<String>, _>("diff_changed_columns")?,
        image: r.try_get::<Option<String>, _>(G::Image.as_str())?,
        severity: None,
        code: None,
        step_id: None,
        muted: None,
        muted_chip: Vec::new(),
        score: None,
        link: None,
    })
}

/// The rows kept of one document: those that say the words asked for
/// themselves, as its own row says its title, else those only its title
/// says them for (`by_title`). So a phrase of a chat's name opens the chat,
/// and beside `from:`, which drops the chat's own row, that person's
/// messages in it.
fn said_first(rows: Vec<String>, by_title: &std::collections::HashSet<String>) -> Vec<String> {
    if by_title.len() == rows.len() {
        return rows;
    }
    rows.into_iter().filter(|r| !by_title.contains(r)).collect()
}

impl DoltRepo {
    /// `read` of every document the structured terms of `q` match.
    async fn matching(
        &self,
        q: &ParsedQuery,
        read: Matched,
    ) -> Result<Vec<sqlx::sqlite::SqliteRow>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        let q = at.read_at(q).await?;
        let (sql, params) = matching_sql(at.datalib_nodes, read, &q);
        // Audited: as `search` — a literal table name, literal columns, a
        // literal index name and `build_where`'s static column names;
        // every value is bound.
        let mut query = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.list_matches_by_document"),
            sql,
        )
        .query();
        for p in &params {
            query = query.bind(p);
        }
        query
            .fetch_all(&mut *at.tx)
            .await
            .map_err(|e| RepoError::Internal(e.to_string()))
    }

    /// The directory is created here, the file never is. The server's
    /// watcher arms its watch on this directory when it exists, and a
    /// grid that learns of the first `unified_grid_and_search_index` pass from that watch
    /// needs it armed before the pass, not after.
    pub async fn open(root: Arc<PathBuf>) -> Result<Self, sqlx::Error> {
        let db_path = datalib_core::layout::grid_index_db(&root);
        if let Some(dir) = db_path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        Ok(Self {
            pool: tokio::sync::Mutex::new(None),
            db_path,
        })
    }

    /// The index at the generation it is at now, or `None` while the
    /// `unified_grid_and_search_index` step has yet to create it.
    ///
    /// A transaction on a read-only connection to the WAL file reads one
    /// state of it for every statement, and the writer changes it one
    /// whole source per transaction, so a request never sees a
    /// half-written batch.
    async fn pinned(&self) -> Result<Option<At>, RepoError> {
        let Some(conn) = self.acquire().await? else {
            return Ok(None);
        };
        self.begin(conn).await
    }

    /// A connection for one read, once one of [`READS_AT_ONCE`] is free;
    /// `None` while there is no index file.
    async fn acquire(&self) -> Result<Option<sqlx::pool::PoolConnection<sqlx::Sqlite>>, RepoError> {
        let internal = |what: &str, e: sqlx::Error| RepoError::Internal(format!("{what}: {e}"));
        use std::os::unix::fs::MetadataExt;
        let Ok(grid) = std::fs::metadata(&self.db_path).map(|m| m.ino()) else {
            return Ok(None);
        };
        let mut slot = self.pool.lock().await;
        if let Some(stale) = slot.take_if(|r| r.grid != grid) {
            stale.pool.close().await;
        }
        if slot.is_none() {
            let pool = open_plain_readers(&self.db_path, READS_AT_ONCE)
                .await
                .map_err(|e| {
                    RepoError::Internal(format!("open the grid index read-only: {e:#}"))
                })?;
            *slot = Some(Reader { pool, grid });
        }
        let reader = slot.as_ref().expect("opened above");
        let conn = reader
            .pool
            .acquire()
            .await
            .map_err(|e| internal("acquire the grid index reader", e))?;
        Ok(Some(conn))
    }

    /// A read of the index on `conn`, at the generation it is at now.
    async fn begin(
        &self,
        conn: sqlx::pool::PoolConnection<sqlx::Sqlite>,
    ) -> Result<Option<At>, RepoError> {
        let internal = |what: &str, e: sqlx::Error| RepoError::Internal(format!("{what}: {e}"));
        let mut tx = sqlx::Transaction::begin(conn, None)
            .await
            .map_err(|e| internal("begin a read of the grid index", e))?;
        let commit = datalib_pin::generation(&mut *tx)
            .await
            .map_err(|e| internal("read the grid index's generation", e))?;
        let Some(commit) = commit else {
            return Ok(None);
        };
        // Every table and index this build reads is there, or the read is
        // refused here, naming what to run: nothing below reads around a
        // table an older build left out.
        datalib_etl_render::grid_index::require_shape(&mut tx, &self.db_path)
            .await
            .map_err(RepoError::from_anyhow)?;
        Ok(Some(At {
            tx,
            commit,
            datalib_nodes: "datalib_nodes",
            edges: "edges",
        }))
    }
}

/// The values the search terms of `kinds` hold, holding `held`
/// ([`vals_holding`]'s clause, its value bound first) or, `by_name`, a
/// handle seen under a name holding one bound `LIKE` pattern, among the
/// rows `where_sql` keeps in `datalib_nodes` (its values bound after those):
/// each with how many rows hold it, most first.
pub fn term_values_sql(
    datalib_nodes: &str,
    where_sql: &str,
    kinds: &[u8],
    held: &str,
    by_name: bool,
) -> String {
    let names = if by_name {
        " OR v.value IN (SELECT handle FROM names \
             WHERE LOWER(name) LIKE ? ESCAPE '\\')"
            .to_string()
    } else {
        String::new()
    };
    let codes: Vec<String> = kinds.iter().map(u8::to_string).collect();
    let among = if where_sql.is_empty() {
        String::new()
    } else {
        format!(" AND t.row_id IN (SELECT rowid FROM {datalib_nodes}{where_sql})")
    };
    format!(
        "SELECT v.value, count(DISTINCT t.row_id) FROM terms t \
         JOIN vals v ON v.val_id = t.val_id \
         WHERE t.kind IN ({}) AND ({held}{names}){among} \
         GROUP BY v.val_id ORDER BY 2 DESC, 1 LIMIT {MAX_VALUES}",
        codes.join(", ")
    )
}

/// One group as `group_sql` counts it: its values, its count, and its
/// newest row's primary key.
type GroupKey = (Vec<Option<String>>, u64, String);

// Pairs each group with its sample, which the caller read in key order.
fn grouping<R>(
    keys: Vec<GroupKey>,
    samples: Vec<R>,
    truncated: bool,
    commit: String,
) -> Grouping<R> {
    let groups = keys
        .into_iter()
        .zip(samples)
        .map(|((values, count, _), sample)| GroupCount {
            values,
            count,
            sample,
        })
        .collect();
    Grouping {
        groups,
        truncated,
        at: Some(commit),
    }
}

impl At {
    /// The cards `sql` reads for the strings in `of`.
    async fn person_records(
        &mut self,
        sql: Sql,
        of: &[String],
    ) -> Result<Vec<crate::people::HandleRow>, RepoError> {
        if of.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<PersonRecord> = sql
            .query_as()
            .bind(json_array(of)?)
            .fetch_all(&mut *self.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("read people: {e}")))?;
        rows.into_iter()
            .map(|row| {
                let contact: NormalizedContact =
                    serde_json::from_str(&row.contact_json).map_err(|e| {
                        RepoError::Internal(format!(
                            "a source contact for {} will not read: {e}",
                            row.handle
                        ))
                    })?;
                if contact.source_id != row.source_id {
                    return Err(RepoError::Internal(format!(
                        "record {} is filed under {} but says {}",
                        row.record_id, row.source_id, contact.source_id
                    )));
                }
                Ok(crate::people::HandleRow {
                    handle: row.handle,
                    contact,
                })
            })
            .collect()
    }

    /// How many rows of each source showed each of `handles` under each
    /// name.
    async fn shown(
        &mut self,
        handles: &[String],
    ) -> Result<Vec<crate::people::ShownRow>, RepoError> {
        if handles.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<(String, String, Option<String>, bool, i64)> = SHOWN_SQL
            .query_as()
            .bind(json_array(handles)?)
            .fetch_all(&mut *self.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("read the names rows showed: {e}")))?;
        Ok(rows
            .into_iter()
            .map(
                |(handle, source_id, name, wrote, n)| crate::people::ShownRow {
                    handle,
                    source_id,
                    name,
                    wrote,
                    rows: n.max(0) as u64,
                },
            )
            .collect())
    }

    /// How many rows each of `handles` wrote in each of `sources`, and its
    /// newest.
    async fn authored(
        &mut self,
        handles: &std::collections::BTreeSet<String>,
        sources: &std::collections::BTreeSet<String>,
    ) -> Result<crate::people::Authored, RepoError> {
        let encode = |v: &std::collections::BTreeSet<String>| {
            serde_json::to_string(v).map_err(|e| RepoError::Internal(format!("encode: {e}")))
        };
        let wrote: Vec<(String, String, i64, Option<String>)> = AUTHORED_SQL
            .query_as()
            .bind(encode(handles)?)
            .bind(encode(sources)?)
            .fetch_all(&mut *self.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("count what people wrote: {e}")))?;
        Ok(wrote
            .into_iter()
            .map(|(handle, source, n, last_at)| {
                let items = n.max(0) as u64;
                ((handle, source), Seen { items, last_at })
            })
            .collect())
    }

    /// Every full number a card holds or a row names ending in one of
    /// `last_digits`.
    async fn full_numbers(&mut self, last_digits: &[String]) -> Result<Vec<Handle>, RepoError> {
        if last_digits.is_empty() {
            return Ok(Vec::new());
        }
        let handles: Vec<String> = FULL_NUMBERS_SQL
            .query_scalar()
            .bind(json_array(last_digits)?)
            .fetch_all(&mut *self.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("read numbers by their digits: {e}")))?;
        Ok(handles.iter().filter_map(|h| Handle::parse(h)).collect())
    }

    /// `q` with each `at:` told what puts a row there, and a place or a time
    /// told which tracks were there then, read at this commit.
    async fn read_at<'q>(
        &mut self,
        q: &'q ParsedQuery,
    ) -> Result<std::borrow::Cow<'q, ParsedQuery>, RepoError> {
        let nodes = q.nodes();
        let tracks = crate::tracks::read(&mut self.tx, q).await;
        let tracks =
            tracks.map_err(|e| RepoError::Internal(format!("look for recorded tracks: {e}")))?;
        if nodes.is_empty() && tracks == q.tracks {
            return Ok(std::borrow::Cow::Borrowed(q));
        }
        let mut read = std::collections::HashMap::new();
        for node in nodes {
            let facts: Result<(bool, bool, bool), _> = crate::at_node::FACTS_SQL
                .query_as()
                .bind(&node)
                .fetch_one(&mut *self.tx)
                .await;
            match facts {
                Ok((held, filed, own)) => {
                    read.insert(node, Arms { held, filed, own });
                }
                Err(e) => return Err(RepoError::Internal(format!("look at {node}: {e}"))),
            }
        }
        let mut q = q.clone().with_arms(&read);
        q.tracks = tracks;
        Ok(std::borrow::Cow::Owned(q))
    }

    /// Runs [`listing_sql`].
    async fn listed(
        &mut self,
        q: &ParsedQuery,
        sort: &[Sort],
        within: &[Within],
    ) -> Result<Vec<String>, RepoError> {
        let (sql, params) = listing_sql(q, sort, within);
        // Audited: every column name is a column enum's `as_str`, and every
        // value bound.
        let sql = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.list_sorted_keys"),
            sql,
        );
        let mut query = sql.query_scalar::<String>();
        for p in &params {
            query = query.bind(p);
        }
        let uuids = query
            .fetch_one(&mut *self.tx)
            .await
            .map_err(|e| RepoError::Internal(e.to_string()))?;
        serde_json::from_str(&uuids)
            .map_err(|e| RepoError::Internal(format!("read the listed uuids: {e}")))
    }

    /// The stamp `column` holds for the row `uuid`: `None` for a row that is
    /// gone, `Some(None)` for one with none.
    async fn stamp_of(
        &mut self,
        uuid: &str,
        column: DatalibNodeColumn,
    ) -> Result<Option<Option<String>>, RepoError> {
        // Audited: the column is a column enum's `as_str`.
        let sql = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.read_stamp"),
            format!(
                "SELECT {} FROM datalib_nodes WHERE uuid = ?",
                column.as_str()
            ),
        );
        sql.query_scalar()
            .bind(uuid)
            .fetch_optional(&mut *self.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("read the stamp of {uuid}: {e}")))
    }

    /// Runs [`groups_sql`], or the same search off the kind's own table:
    /// at most [`MAX_GROUPS`] groups, and whether there were more.
    async fn group_keys(
        &mut self,
        q: &ParsedQuery,
        by: &[RowValue<DatalibNodeColumn>],
        among: Option<&[String]>,
    ) -> Result<(Vec<GroupKey>, bool), RepoError> {
        let off_the_kinds_table = among
            .is_none()
            .then(|| crate::kind_columns::groups_off_the_kinds_table(q, by))
            .flatten();
        let (sql, params) = match off_the_kinds_table {
            Some((sql, params)) => (
                Sql::dynamic(
                    sql_id!("unified_grid_and_search_index.list_group_keys_of_kind"),
                    sql,
                ),
                params,
            ),
            None => {
                let (sql, params) = groups_sql(q, by, among);
                (
                    Sql::dynamic(
                        sql_id!("unified_grid_and_search_index.list_group_keys"),
                        sql,
                    ),
                    params,
                )
            }
        };
        // Audited: as `listed`; a kind's table and columns are `&'static str`.
        let mut query = sql.query();
        for p in &params {
            query = query.bind(p);
        }
        let rows = query
            .fetch_all(&mut *self.tx)
            .await
            .map_err(|e| RepoError::Internal(e.to_string()))?;
        let n = by.len();
        let truncated = rows.len() > MAX_GROUPS;
        let groups = rows[..rows.len().min(MAX_GROUPS)]
            .iter()
            .map(|r| {
                (
                    (0..n).map(|i| r.get::<Option<String>, _>(i)).collect(),
                    r.get::<i64, _>(n) as u64,
                    r.get::<String, _>(n + 1),
                )
            })
            .collect();
        Ok((groups, truncated))
    }

    /// The values `reads` holds that hold `typed`, among the rows `q`
    /// keeps, with how many rows hold each, most first.
    async fn held_values(
        &mut self,
        q: &ParsedQuery,
        reads: Reads<DatalibNodeColumn>,
        typed: &str,
    ) -> Result<Vec<(String, u64)>, RepoError> {
        let (where_sql, params) = where_within(q, &[]);
        let (sql, binds) = match reads {
            Reads::Column(k) => (
                Sql::dynamic(
                    sql_id!("unified_grid_and_search_index.count_column_values"),
                    values_sql(self.datalib_nodes, &where_sql, k.column),
                ),
                // Audited: as `listed`; the column is a `&'static str`.
                params.into_iter().chain([like_pattern(typed)]).collect(),
            ),
            Reads::OfKind(column) => (
                // Audited: the tables and columns are `&'static str`, and
                // every value is bound.
                Sql::dynamic(
                    sql_id!("unified_grid_and_search_index.count_values_of_kind"),
                    crate::kind_columns::values_sql(self.datalib_nodes, &where_sql, column),
                ),
                std::iter::once(like_pattern(typed)).chain(params).collect(),
            ),
            Reads::Under(under) => {
                let Some(sql) = crate::under_node::names_sql(under) else {
                    return Ok(Vec::new());
                };
                let key = match under {
                    crate::under_node::Under::Key(key) => Some(key.as_str().to_string()),
                    _ => None,
                };
                (sql, key.into_iter().chain([like_pattern(typed)]).collect())
            }
            Reads::Terms(key) => {
                let kinds: Vec<u8> = key.kinds().iter().map(|k| k.code()).collect();
                if kinds.is_empty() {
                    return Ok(Vec::new());
                }
                let (held, needle) = vals_holding("v.val_id", typed);
                // Audited: the kinds are the enum's codes, the table names
                // are `&'static str`, and every value is bound.
                let sql = Sql::dynamic(
                    sql_id!("unified_grid_and_search_index.count_term_values"),
                    term_values_sql(self.datalib_nodes, &where_sql, &kinds, &held, key.person),
                );
                let by_name = key.person.then(|| like_pattern(typed));
                (
                    sql,
                    std::iter::once(needle)
                        .chain(by_name)
                        .chain(params)
                        .collect::<Vec<String>>(),
                )
            }
            Reads::At
            | Reads::Muted
            | Reads::Before
            | Reads::After
            | Reads::Is
            | Reads::Semantic => return Ok(Vec::new()),
        };
        let mut query = sql.query();
        for b in &binds {
            query = query.bind(b);
        }
        let rows = query
            .fetch_all(&mut *self.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("read the values of a key: {e}")))?;
        Ok(rows
            .iter()
            .map(|r| (r.get::<String, _>(0), r.get::<i64, _>(1) as u64))
            .collect())
    }

    /// The spellings of `value` that `reads` holds, ignoring case.
    async fn spellings(
        &mut self,
        reads: Reads<DatalibNodeColumn>,
        value: &str,
    ) -> Result<Vec<String>, RepoError> {
        let (upper, lower) = (value.to_ascii_uppercase(), value.to_ascii_lowercase());
        let (sql, binds) = match reads {
            Reads::Column(k) => {
                let index = crate::held::index_of(k.column).ok_or_else(|| {
                    RepoError::Internal(format!(
                        "`{}:` folds case, and no index starts with {}",
                        k.key,
                        k.column.as_str()
                    ))
                })?;
                // Audited: the table, the column and the index are
                // `&'static str`; the value is bound.
                let sql = Sql::dynamic(
                    sql_id!("unified_grid_and_search_index.fold_column_value"),
                    crate::held::column_spellings_sql(self.datalib_nodes, k.column.as_str(), index),
                );
                (sql, vec![upper, lower, value.to_string()])
            }
            Reads::OfKind(column) => {
                // Audited: as for a column.
                let sql = Sql::dynamic(
                    sql_id!("unified_grid_and_search_index.fold_value_of_kind"),
                    column.spellings_sql(),
                );
                (sql, vec![upper, lower, value.to_string()])
            }
            Reads::Under(under) => {
                let ranges = serde_json::to_string(&crate::held::case_ranges(value))
                    .map_err(|e| RepoError::Internal(format!("encode ranges: {e}")))?;
                match under {
                    crate::under_node::Under::Key(key) => (
                        crate::held::NODE_NAME_SPELLINGS,
                        vec![ranges, value.to_string(), key.as_str().to_string()],
                    ),
                    crate::under_node::Under::Subject => (
                        crate::held::DOCUMENT_NAME_SPELLINGS,
                        vec![ranges, value.to_string()],
                    ),
                    crate::under_node::Under::Id => return Ok(vec![value.to_string()]),
                }
            }
            Reads::Terms(_)
            | Reads::At
            | Reads::Muted
            | Reads::Before
            | Reads::After
            | Reads::Is
            | Reads::Semantic => return Ok(vec![value.to_string()]),
        };
        let mut query = sql.query_scalar::<String>();
        for b in &binds {
            query = query.bind(b);
        }
        query
            .fetch_all(&mut *self.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("read how {value:?} is spelled: {e}")))
    }

    /// Whether `term`'s clause alone, without its `-`, keeps a row.
    async fn any_row(&mut self, term: &FilterTerm<DatalibNodeColumn>) -> Result<bool, RepoError> {
        let mut alone = parse_query("");
        alone.terms = vec![FilterTerm {
            negate: false,
            ..term.clone()
        }];
        let (where_sql, params) = build_where(&alone);
        // Audited: built by `build_where`, which binds every value.
        let sql = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.any_row_of_term"),
            format!("SELECT 1 FROM {}{where_sql} LIMIT 1", self.datalib_nodes),
        );
        let mut query = sql.query();
        for p in &params {
            query = query.bind(p);
        }
        let row = query
            .fetch_optional(&mut *self.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("look for a row of a term: {e}")))?;
        Ok(row.is_some())
    }

    /// The nodes above each of `starts` that has any, top first.
    async fn nodes_above(
        &mut self,
        starts: &[String],
    ) -> Result<std::collections::HashMap<String, Vec<AboveNode>>, RepoError> {
        let mut above: std::collections::HashMap<String, Vec<AboveNode>> =
            std::collections::HashMap::new();
        if starts.is_empty() {
            return Ok(above);
        }
        let wanted = serde_json::to_string(starts)
            .map_err(|e| RepoError::Internal(format!("encode nodes: {e}")))?;
        let rows = NODES_ABOVE_SQL
            .query_as::<(String, String, Option<String>, String, Option<String>)>()
            .bind(wanted)
            .fetch_all(&mut *self.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("read the nodes above rows: {e}")))?;
        for (start, uuid, name, kind, search_key) in rows {
            above.entry(start).or_default().push(AboveNode {
                uuid,
                name,
                kind,
                search_key,
            });
        }
        Ok(above)
    }

    /// Each of `documents` as the last of a row's [`SearchRow::above`]:
    /// its document row's name, where it has one, and kind.
    async fn documents_as_nodes(
        &mut self,
        documents: &[String],
    ) -> Result<std::collections::HashMap<String, AboveNode>, RepoError> {
        if documents.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let wanted = serde_json::to_string(documents)
            .map_err(|e| RepoError::Internal(format!("encode documents: {e}")))?;
        let sql = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.read_documents_as_nodes"),
            format!(
                "SELECT document_uuid AS uuid, NULLIF(name, '') AS name, kind, \
                        NULL AS search_key FROM {} \
             INDEXED BY nodes_by_document \
             WHERE document_uuid IN (SELECT value FROM json_each(?)) \
               AND is_document = 1",
                self.datalib_nodes
            ),
        );
        // Audited: the table name is a literal; the uuids are one bound array.
        match sql
            .query_as::<AboveNode>()
            .bind(wanted)
            .fetch_all(&mut *self.tx)
            .await
        {
            Ok(rows) => Ok(rows.into_iter().map(|n| (n.uuid.clone(), n)).collect()),
            Err(e) => Err(RepoError::Internal(format!("read documents: {e}"))),
        }
    }
}

#[async_trait]
impl IndexRepo for DoltRepo {
    async fn head(&self) -> Result<Option<String>, RepoError> {
        Ok(self.pinned().await?.map(|at| at.commit))
    }

    async fn places(
        &self,
        parent: &str,
        after: &Key,
        limit: usize,
    ) -> Result<PlacesPage, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(PlacesPage::default());
        };
        let read: Result<Vec<Place>, _> = places::LEVEL_SQL
            .query_as()
            .bind(parent)
            .bind(&after.sort_key)
            .bind(&after.uuid)
            .bind((limit + 1) as i64)
            .fetch_all(&mut *at.tx)
            .await;
        let mut read =
            read.map_err(|e| RepoError::Internal(format!("list the places in {parent}: {e}")))?;
        let docs: Vec<&str> = read
            .iter()
            .filter(|p| p.document_uuid.as_deref() == Some(&p.uuid))
            .map(|p| p.uuid.as_str())
            .collect();
        let mut named = named_after(&mut at, &docs).await?;
        for place in &mut read {
            place.named_after = named.remove(&place.uuid).unwrap_or_default();
        }
        Ok(places::page(read, limit, at.commit))
    }

    async fn node(&self, uuid: &str) -> Result<Option<places::Node>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(None);
        };
        let node: Option<places::Node> = places::NODE_SQL
            .query_as()
            .bind(uuid)
            .fetch_optional(&mut *at.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("read the node {uuid}: {e}")))?;
        let Some(mut node) = node else {
            return Ok(None);
        };
        // Only the conversation is named after its people: what is in it, a
        // message or a problem, has a name or a text of its own.
        if node.document_uuid.as_deref() == Some(uuid) {
            node.named_after = named_after(&mut at, &[uuid])
                .await?
                .remove(uuid)
                .unwrap_or_default();
        }
        Ok(Some(node))
    }

    async fn ancestors(&self, uuid: &str) -> Result<Vec<places::Ancestor>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        places::ANCESTORS_SQL
            .query_as()
            .bind(uuid)
            .bind(datalib_schema::providers::Provider::Datalib.as_str())
            .fetch_all(&mut *at.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("read the nodes above {uuid}: {e}")))
    }

    async fn said_by_sources(
        &self,
        nodes: &[String],
    ) -> Result<Vec<crate::source_said::SourceSaid>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        let json = |v: &[String]| serde_json::Value::from(v.to_vec()).to_string();
        let found: Vec<(i64, String, String)> = crate::source_said::SOURCE_SAID_SQL
            .query_as()
            .bind(json(nodes))
            .bind(crate::source_said::kind_codes())
            .fetch_all(&mut *at.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("read what the sources said: {e}")))?;
        Ok(found
            .into_iter()
            .filter_map(|(kind, value, source)| crate::source_said::said_of(kind, value, source))
            .collect())
    }

    async fn holding_places(&self, nodes: &[String]) -> Result<Vec<String>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        let nodes = serde_json::to_string(nodes)
            .map_err(|e| RepoError::Internal(format!("write the nodes as JSON: {e}")))?;
        match places::HOLDING_PLACES_SQL
            .query_scalar()
            .bind(nodes)
            .fetch_all(&mut *at.tx)
            .await
        {
            Ok(sources) => Ok(sources),
            Err(e) => Err(RepoError::Internal(format!(
                "list the nodes that hold places: {e}"
            ))),
        }
    }

    async fn below(
        &self,
        nodes: &[String],
    ) -> Result<std::collections::HashMap<String, places::Below>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(std::collections::HashMap::new());
        };
        let nodes = serde_json::to_string(nodes).map_err(|e| RepoError::Internal(e.to_string()))?;
        let rows = places::BELOW_SQL
            .query()
            .bind(nodes)
            .fetch_all(&mut *at.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("count the rows below the nodes: {e}")))?;
        rows.iter()
            .map(|row| {
                Ok((
                    row.try_get("node_uuid")?,
                    <places::Below as sqlx::FromRow<_>>::from_row(row)?,
                ))
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(|e| RepoError::Internal(format!("read a node's counts: {e}")))
    }

    async fn source_ids(&self) -> Result<Vec<String>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        // Audited: `datalib_nodes` is a literal table name.
        let query = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.list_source_ids"),
            format!("SELECT DISTINCT source_id FROM {}", at.datalib_nodes),
        );
        match query.query_scalar().fetch_all(&mut *at.tx).await {
            Ok(sources) => Ok(sources),
            Err(e) => Err(RepoError::Internal(e.to_string())),
        }
    }

    async fn ordered_uuids(
        &self,
        q: &ParsedQuery,
        sort: &[Sort],
        within: &[Within],
    ) -> Result<Listing, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Listing::default());
        };
        let q = at.read_at(q).await?;
        let uuids = at.listed(&q, sort, within).await?;
        Ok(Listing {
            uuids,
            at: Some(at.commit),
        })
    }

    async fn count_after(
        &self,
        listed: &[&str],
        column: DatalibNodeColumn,
        utc: &str,
    ) -> Result<usize, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(0);
        };
        // Those after `utc` come first. A sync since the listing may have
        // removed a row: the next one still there answers for it.
        let (mut after, mut end) = (0, listed.len());
        while after < end {
            let middle = after + (end - after) / 2;
            let mut looked_at = middle;
            let stamp = loop {
                if looked_at == end {
                    break None;
                }
                match at.stamp_of(listed[looked_at], column).await? {
                    Some(stamp) => break stamp,
                    None => looked_at += 1,
                }
            };
            if stamp.is_some_and(|stamp| stamp.as_str() > utc) {
                after = looked_at + 1;
            } else {
                end = middle;
            }
        }
        Ok(after)
    }

    async fn filter_uuids(
        &self,
        q: &ParsedQuery,
        uuids: &[String],
        sort: &[Sort],
        within: &[Within],
    ) -> Result<Listing, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Listing::default());
        };
        let q = at.read_at(q).await?;
        let (where_sql, params) = where_within(&q, within);
        let order = order_by(sort);
        let wanted = serde_json::to_string(uuids)
            .map_err(|e| RepoError::Internal(format!("encode uuids: {e}")))?;
        let joiner = if where_sql.is_empty() {
            " WHERE"
        } else {
            " AND"
        };
        let sql = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.filter_uuids"),
            format!(
                "SELECT uuid FROM {}{where_sql}{joiner} {}{}",
                at.datalib_nodes,
                among_rows(at.datalib_nodes),
                order
                    .as_deref()
                    .map(|o| format!(" ORDER BY {o}"))
                    .unwrap_or_default()
            ),
        );
        let mut query = sql.query_scalar::<String>();
        for p in params.iter().chain([&wanted]) {
            query = query.bind(p);
        }
        let kept = query
            .fetch_all(&mut *at.tx)
            .await
            .map_err(|e| RepoError::Internal(e.to_string()))?;
        let uuids = match order {
            Some(_) => kept,
            None => {
                let kept: std::collections::HashSet<String> = kept.into_iter().collect();
                let mut ranked: Vec<String> = uuids
                    .iter()
                    .filter(|u| kept.contains(*u))
                    .cloned()
                    .collect();
                // A score sort, which sorts alone, is the ranking itself;
                // ascending reads it from the bottom.
                if sort.first().is_some_and(|s| !s.descending) {
                    ranked.reverse();
                }
                ranked
            }
        };
        Ok(Listing {
            uuids,
            at: Some(at.commit),
        })
    }

    async fn group_counts(
        &self,
        q: &ParsedQuery,
        by: &[RowValue<DatalibNodeColumn>],
        among: Option<&[String]>,
    ) -> Result<Grouping, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Grouping::default());
        };
        let q = at.read_at(q).await?;
        let (keys, truncated) = at.group_keys(&q, by, among).await?;
        let sample_uuids: Vec<String> = keys.iter().map(|(_, _, uuid)| uuid.clone()).collect();
        // In the same snapshot as the counts, so every group's sample
        // is there and the samples line up with the groups one for one.
        let samples = rows_in(&mut at, &sample_uuids).await?;
        Ok(grouping(keys, samples, truncated, at.commit))
    }

    async fn key_values(
        &self,
        q: &ParsedQuery,
        key: &keys::Key<DatalibNodeColumn>,
        typed: &str,
        configured: &keys::Configured,
    ) -> Result<Vec<(String, Option<u64>)>, RepoError> {
        if let Values::Words(words) = key.values() {
            let typed = typed.to_lowercase();
            return Ok(words
                .into_iter()
                .filter(|w| w.to_lowercase().contains(&typed))
                .map(|w| (w.to_string(), None))
                .collect());
        }
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        let q = at.read_at(q).await?;
        let counted = at.held_values(&q, key.reads, typed).await?;
        let defined = match key.values() {
            Values::Defined(set) => set.values(configured),
            _ => Vec::new(),
        };
        Ok(crate::held::beside(counted, defined, typed))
    }

    async fn read_values(
        &self,
        q: ParsedQuery,
        configured: &keys::Configured,
    ) -> Result<ParsedQuery, RepoError> {
        let reads = |t: &FilterTerm<DatalibNodeColumn>| {
            let key = t.key.and_then(|k| keys::grid().find(k));
            key.and_then(|key| crate::held::read_of(key, t)).is_some()
        };
        if q.refusal().is_some() || !q.terms.iter().any(reads) {
            return Ok(q);
        }
        let Some(mut at) = self.pinned().await? else {
            return Ok(q);
        };
        let q = at.read_at(&q).await?.into_owned();
        let mut read = q.clone();
        for (i, term) in q.terms.iter().enumerate() {
            let Some(key) = term.key.and_then(|k| keys::grid().find(k)) else {
                continue;
            };
            let held = match crate::held::read_of(key, term) {
                None => continue,
                Some(crate::held::Read::Spellings) => {
                    let spellings = at.spellings(key.reads, &term.value).await?;
                    let held = !spellings.is_empty();
                    read.terms[i].held = Some(spellings);
                    held
                }
                Some(crate::held::Read::AnyRow) => at.any_row(term).await?,
            };
            if held {
                continue;
            }
            let defined = match key.values() {
                Values::Defined(set) => set.values(configured),
                _ => Vec::new(),
            };
            if let Some(v) = defined.iter().find(|v| key.case.same(v, &term.value)) {
                read.terms[i].held = Some(vec![v.clone()]);
                continue;
            }
            let there = at.held_values(&parse_query(""), key.reads, "").await?;
            let there = crate::held::beside(there, defined, "");
            return Ok(read.refused(crate::held::not_held(key, term, &there)));
        }
        Ok(read)
    }

    async fn cell_counts(
        &self,
        q: &ParsedQuery,
        resolution: datalib_h3::Resolution,
        ranges: Option<&[std::ops::RangeInclusive<i64>]>,
        among: Option<&[String]>,
    ) -> Result<Vec<(i64, i64)>, RepoError> {
        if ranges.is_some_and(|r| r.is_empty()) || among.is_some_and(|a| a.is_empty()) {
            return Ok(Vec::new());
        }
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        let q = at.read_at(q).await?;
        let among = among
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| RepoError::Internal(format!("encode row ids: {e}")))?;
        let (sql, params) = crate::db::cell_counts_sql(
            at.datalib_nodes,
            &q,
            datalib_h3::parent_bits(resolution),
            ranges,
            among.as_deref(),
        );
        // Audited: a literal table and index name, the parent bits computed
        // from the resolution, `build_where`'s static column names; every
        // value, the ranges among them, is bound.
        let mut query = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.count_rows_by_cell"),
            sql,
        )
        .query_as::<(i64, i64)>();
        for p in &params {
            query = query.bind(p);
        }
        query
            .fetch_all(&mut *at.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("count rows by cell: {e}")))
    }

    async fn track_resolutions(&self) -> Result<Vec<datalib_h3::Resolution>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        crate::tracks::held(&mut at.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("list tracks' resolutions: {e}")))
    }

    async fn track_counts(
        &self,
        q: &ParsedQuery,
        drawn: datalib_h3::Resolution,
        ranges: &[std::ops::RangeInclusive<i64>],
        among: Option<&[String]>,
    ) -> Result<Vec<(i64, i64)>, RepoError> {
        if ranges.is_empty() || among.is_some_and(|a| a.is_empty()) {
            return Ok(Vec::new());
        }
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        let q = at.read_at(q).await?;
        crate::tracks::counts(&mut at.tx, at.datalib_nodes, &q, drawn, ranges, among)
            .await
            .map_err(|e| RepoError::Internal(format!("count tracks by cell: {e}")))
    }

    async fn rows_by_uuids(&self, uuids: &[String]) -> Result<Vec<SearchRow>, RepoError> {
        if uuids.is_empty() {
            return Ok(Vec::new());
        }
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        rows_in(&mut at, uuids).await
    }

    async fn chat_meta(&self, document_uuid: &str) -> Result<Option<ChatMeta>, RepoError> {
        // The document's own row, where the index holds it; else any row
        // in it.
        let Some(mut at) = self.pinned().await? else {
            return Ok(None);
        };
        let sql = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.read_chat_meta"),
            format!(
                "SELECT source_id, name, created_at, source_label, source_url, image \
             FROM {} \
             WHERE document_uuid = ? \
             ORDER BY is_document DESC \
             LIMIT 1",
                at.datalib_nodes
            ),
        );
        // Audited: `at.datalib_nodes` is a literal; the uuid is bound.
        let row = match sql
            .query()
            .bind(document_uuid)
            .fetch_optional(&mut *at.tx)
            .await
        {
            Ok(row) => row,
            Err(e) => return Err(RepoError::Internal(e.to_string())),
        };
        let Some(r) = row else { return Ok(None) };
        // Decoded as `Option<String>`, so a SQL NULL is `None`: read into a
        // bare `String` the sqlite driver hands back `""` for NULL and the
        // header would show an empty project rather than none (#13).
        let text = |col: &str| r.try_get::<Option<String>, _>(col);
        let above = at
            .nodes_above(&[document_uuid.to_string()])
            .await?
            .remove(document_uuid)
            .unwrap_or_default();
        Ok(Some(ChatMeta {
            source_id: text("source_id")?,
            name: text("name")?,
            above,
            created_at: text("created_at")?,
            source_label: text("source_label")?,
            image: text("image")?,
            source_url: text("source_url")?,
        }))
    }

    async fn document_problems(
        &self,
        document_uuid: &str,
    ) -> Result<Vec<DocumentProblem>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        let failed =
            |e: sqlx::Error| RepoError::Internal(format!("read the document's problems: {e}"));
        let rows = DOCUMENT_PROBLEMS_SQL
            .query()
            .bind(document_uuid)
            .bind(datalib_etl_render::problem::Severity::Error.as_str())
            .bind(MAX_DOCUMENT_PROBLEMS)
            .fetch_all(&mut *at.tx)
            .await
            .map_err(failed)?;
        rows.iter()
            .map(|r| {
                Ok(DocumentProblem {
                    uuid: r.try_get("uuid")?,
                    severity: r.try_get("severity")?,
                    code: r.try_get("code")?,
                    message: r.try_get::<Option<String>, _>("name")?.unwrap_or_default(),
                    about: r.try_get("parent_uuid")?,
                    first_seen_at: r.try_get("created_at")?,
                })
            })
            .collect::<Result<_, _>>()
            .map_err(failed)
    }

    async fn list_docs(&self, limit: usize) -> Result<Vec<DocRow>, RepoError> {
        // Newest first, undated rows last — the picker leads with what
        // the user most recently ingested. `created_at` is a text
        // column of ISO-ish timestamps, so lexicographic DESC is
        // chronological enough.
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        let sql = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.list_recent_documents"),
            format!(
                "SELECT document_uuid, name AS title, kind, provider, created_at \
             FROM {} \
             WHERE is_document = 1 \
             ORDER BY created_at IS NULL, created_at DESC \
             LIMIT ?",
                at.datalib_nodes
            ),
        );
        // Audited: `at.datalib_nodes` is a literal; the limit is bound.
        let rows = match sql.query().bind(limit as i64).fetch_all(&mut *at.tx).await {
            Ok(rows) => rows,
            Err(e) => return Err(RepoError::Internal(e.to_string())),
        };
        Ok(rows
            .into_iter()
            .map(|r| {
                Ok::<_, sqlx::Error>(DocRow {
                    document_uuid: r.try_get("document_uuid")?,
                    title: r.try_get("title")?,
                    kind: r.try_get("kind")?,
                    provider: r.try_get("provider")?,
                    created_at: r.try_get("created_at")?,
                })
            })
            .collect::<Result<_, _>>()?)
    }

    async fn document_rows(&self) -> Result<Vec<MapDocRow>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        // Audited: `at.datalib_nodes` is a literal; no values.
        let rows = match Sql::dynamic(
            sql_id!("unified_grid_and_search_index.list_document_rows"),
            format!(
                "SELECT document_uuid, source_id, name, provider, source_label, \
                    kind, created_at \
               FROM {} \
              WHERE is_document = 1 AND document_uuid IS NOT NULL",
                at.datalib_nodes
            ),
        )
        .query()
        .fetch_all(&mut *at.tx)
        .await
        {
            Ok(rows) => rows,
            Err(e) => return Err(RepoError::Internal(e.to_string())),
        };
        Ok(rows
            .into_iter()
            .map(|r| {
                let provider: Option<String> = r.try_get("provider")?;
                Ok::<_, sqlx::Error>(MapDocRow {
                    document_uuid: r.try_get("document_uuid")?,
                    source_id: r
                        .try_get::<Option<String>, _>("source_id")?
                        .unwrap_or_default(),
                    title: r.try_get::<Option<String>, _>("name")?.unwrap_or_default(),
                    provider: provider.unwrap_or_default(),
                    source_label: r.try_get("source_label")?,
                    kind: r.try_get("kind")?,
                    created_at: r.try_get("created_at")?,
                })
            })
            .collect::<Result<_, _>>()?)
    }

    async fn matching_documents(
        &self,
        q: &ParsedQuery,
    ) -> Result<std::collections::HashSet<String>, RepoError> {
        let rows = self.matching(q, Matched::Documents).await?;
        rows.iter()
            .map(|r| r.try_get::<String, _>("document_uuid"))
            .collect::<Result<_, _>>()
            .map_err(|e| RepoError::Internal(format!("decode document_uuid: {e}")))
    }

    async fn matching_rows(&self, q: &ParsedQuery) -> Result<Vec<MatchingRows>, RepoError> {
        let rows = self.matching(q, Matched::Rows).await?;
        rows.iter()
            .map(|r| {
                Ok(MatchingRows {
                    document_uuid: r.try_get("document_uuid")?,
                    uuids: said_first(
                        serde_json::from_str(r.try_get("uuids")?)?,
                        &serde_json::from_str(r.try_get("by_title")?)?,
                    ),
                    own_row: r.try_get::<i64, _>("own_row")? != 0,
                })
            })
            .collect::<anyhow::Result<_>>()
            .map_err(|e| RepoError::Internal(format!("decode a document's matching rows: {e}")))
    }

    async fn missing_rows(
        &self,
        uuids: &[String],
    ) -> Result<std::collections::HashSet<String>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Default::default());
        };
        let asked = serde_json::to_string(uuids)
            .map_err(|e| RepoError::Internal(format!("encode row ids: {e}")))?;
        // The missing, which are nearly always none, not the found: a
        // common word finds a hundred thousand rows.
        // Audited: `at.datalib_nodes` is a literal; the ids are bound.
        let missing = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.list_missing_rows"),
            format!(
                "SELECT e.value FROM json_each(?) e WHERE NOT EXISTS \
                 (SELECT 1 FROM {} WHERE uuid = e.value)",
                at.datalib_nodes
            ),
        )
        .query_scalar::<String>()
        .bind(asked)
        .fetch_all(&mut *at.tx)
        .await
        .map_err(|e| RepoError::Internal(format!("look for missing rows: {e}")))?;
        Ok(missing.into_iter().collect())
    }

    async fn authors(&self) -> Result<Vec<crate::authors::Author>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        let rows: Vec<(String, Option<String>, i64, Option<String>)> = AUTHORS_SQL
            .query_as()
            .fetch_all(&mut *at.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("count what everyone wrote: {e}")))?;
        Ok(crate::authors::authors(
            rows.into_iter()
                .map(|(handle, author, n, last_at)| crate::authors::AuthorRow {
                    handle,
                    author,
                    items: n.max(0) as u64,
                    last_at,
                })
                .collect(),
        ))
    }

    async fn nodes_above(&self, uuids: &[String]) -> Result<Vec<(String, String)>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        ANCESTORS_SQL
            .query_as()
            .bind(json_array(uuids)?)
            .fetch_all(&mut *at.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("list the nodes above: {e}")))
    }

    async fn named(&self) -> Result<Vec<(String, String)>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        NAMED_SQL
            .query_as()
            .fetch_all(&mut *at.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("list everyone the sources name: {e}")))
    }

    async fn people(
        &self,
        handles: &[String],
        pages: &[String],
    ) -> Result<crate::people::PeopleRows, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Default::default());
        };
        let holding = at.person_records(PEOPLE_SQL, handles).await?;
        let accounts: Vec<(String, String)> = ACCOUNTS_SQL
            .query_as()
            .fetch_all(&mut *at.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("read the account handles: {e}")))?;
        // An account is named by the rows of each of its handles.
        let owning: std::collections::BTreeSet<&str> = accounts
            .iter()
            .filter(|(h, _)| handles.contains(h))
            .map(|(_, source)| source.as_str())
            .collect();
        let named: std::collections::BTreeSet<String> = handles
            .iter()
            .cloned()
            .chain(
                accounts
                    .iter()
                    .filter(|(_, source)| owning.contains(source.as_str()))
                    .map(|(h, _)| h.clone()),
            )
            .collect();
        let named: Vec<String> = named.into_iter().collect();
        let shown = at.shown(&named).await?;
        let numbers: Vec<Handle> = handles.iter().filter_map(|h| Handle::parse(h)).collect();
        let ends: Vec<String> = numbers
            .iter()
            .filter_map(|h| h.last_digits().map(str::to_string))
            .collect();
        let same_digits = at.person_records(SAME_DIGITS_SQL, &ends).await?;
        let mut same_digits = crate::people::for_each_number(&numbers, same_digits);
        let local: Vec<Handle> = numbers
            .into_iter()
            .filter(|h| h.kind() == HandleKind::TelLocal)
            .collect();
        let ends: Vec<String> = local
            .iter()
            .filter_map(|h| h.last_digits().map(str::to_string))
            .collect();
        let may_be: Vec<String> = at
            .full_numbers(&ends)
            .await?
            .iter()
            .map(|h| h.as_str().to_string())
            .collect();
        let of_full = at.person_records(PEOPLE_SQL, &may_be).await?;
        same_digits.extend(crate::people::for_each_local_number(&local, of_full));
        let pages = at.person_records(CONTACT_PAGES_SQL, pages).await?;
        let cards = || [&holding, &same_digits, &pages].into_iter().flatten();
        let ends: std::collections::BTreeSet<String> = cards()
            .flat_map(|r| &r.contact.handles)
            .filter_map(|h| h.home_digits())
            .map(|d| datalib_handle::last_digits(&d).to_string())
            .collect();
        let ends: Vec<String> = ends.into_iter().collect();
        let full_numbers = at.full_numbers(&ends).await?;
        let mut written_by: std::collections::BTreeSet<String> = cards()
            .flat_map(|r| &r.contact.handles)
            .filter_map(|h| h.handle.as_ref().map(|h| h.as_str().to_string()))
            .collect();
        let mut sources: std::collections::BTreeSet<String> =
            cards().map(|r| r.contact.source_id.clone()).collect();
        for row in &shown {
            written_by.insert(row.handle.clone());
            sources.insert(row.source_id.clone());
        }
        for (handle, source) in &accounts {
            if sources.contains(source) {
                written_by.insert(handle.clone());
            }
        }
        let authored = at.authored(&written_by, &sources).await?;
        Ok(crate::people::PeopleRows {
            asked: handles.to_vec(),
            holding,
            shown,
            accounts,
            same_digits,
            pages,
            full_numbers,
            authored,
        })
    }

    async fn outgoing_edges(&self, document_uuid: &str) -> Result<Vec<EdgeRowOut>, RepoError> {
        // LEFT JOIN so that an edge with a dangling FK (destination no
        // longer in `documents`) still surfaces — the UI can show the
        // raw uuid and the user at least learns the link exists.
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        let sql = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.list_outgoing_edges"),
            format!(
                "SELECT e.edge_uuid, e.src_document_uuid, e.src_anchor_uuid, \
                    e.dst_document_uuid, e.dst_anchor_uuid, e.label, e.kind, \
                    m.name AS dst_title \
             FROM {} e \
             LEFT JOIN {} m INDEXED BY nodes_by_document \
               ON m.document_uuid = e.dst_document_uuid AND m.is_document = 1 \
             WHERE e.src_document_uuid = ? AND e.kind = ?",
                at.edges, at.datalib_nodes
            ),
        );
        // Audited: `at.edges` and `at.datalib_nodes` are literals; the uuid
        // and the kind are bound. The page draws links; a reply is not one.
        let rows = match sql
            .query()
            .bind(document_uuid)
            .bind(datalib_schema::edges::EdgeKind::Link.as_i64())
            .fetch_all(&mut *at.tx)
            .await
        {
            Ok(rs) => rs,
            Err(e) => return Err(RepoError::Internal(format!("read outgoing edges: {e}"))),
        };
        let mut out: Vec<EdgeRowOut> = Vec::with_capacity(rows.len());
        for r in rows {
            // The nullable columns are read as `Option<String>`: a NULL read
            // as a bare `String` comes back `""`, which the UI's
            // `src_anchor_uuid === null` filter then fails to match.
            let edge = EdgeRow {
                edge_uuid: r.try_get("edge_uuid")?,
                src_document_uuid: r.try_get("src_document_uuid")?,
                src_anchor_uuid: r.try_get::<Option<String>, _>("src_anchor_uuid")?,
                dst_document_uuid: r.try_get("dst_document_uuid")?,
                dst_anchor_uuid: r.try_get::<Option<String>, _>("dst_anchor_uuid")?,
                label: r.try_get::<Option<String>, _>("label")?,
                kind: r.try_get("kind")?,
            };
            out.push(EdgeRowOut {
                edge,
                dst_title: r.try_get::<Option<String>, _>("dst_title")?,
            });
        }
        Ok(out)
    }

    async fn indexed_names(
        &self,
        sources: &std::collections::BTreeSet<&str>,
    ) -> Result<std::collections::HashMap<String, datalib_search_index::Names>, RepoError> {
        let mut out = std::collections::HashMap::new();
        let Some(mut at) = self.pinned().await? else {
            return Ok(out);
        };
        for source in sources {
            let names = datalib_search_index::names_of(&mut *at.tx, source)
                .await
                .map_err(|e| RepoError::Internal(format!("{e:#}")))?;
            if !names.is_empty() {
                out.insert(source.to_string(), names);
            }
        }
        Ok(out)
    }

    async fn document_stores(
        &self,
        document_uuids: &[String],
    ) -> Result<std::collections::HashMap<String, DocumentStore>, RepoError> {
        let mut out = std::collections::HashMap::with_capacity(document_uuids.len());
        let Some(mut at) = self.pinned().await? else {
            return Ok(out);
        };
        // Audited: `at.datalib_nodes` is a literal table name; the set is one
        // bound JSON array.
        let sql = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.find_document_stores"),
            format!(
                "SELECT m.uuid, m.source_id, c.store_commit, c.store_tree FROM {} m \
             JOIN source_cursors c ON c.source_id = m.source_id \
             WHERE m.uuid IN (SELECT value FROM json_each(?)) AND m.is_document = 1",
                at.datalib_nodes
            ),
        );
        let rows: Vec<(String, String, String, Option<String>)> = match sql
            .query_as()
            .bind(
                serde_json::to_string(document_uuids)
                    .map_err(|e| RepoError::Internal(e.to_string()))?,
            )
            .fetch_all(&mut *at.tx)
            .await
        {
            Ok(rows) => rows,
            Err(e) => {
                return Err(RepoError::Internal(format!(
                    "read where documents are kept: {e}"
                )))
            }
        };
        for (document_uuid, source_id, commit, tree) in rows {
            out.insert(
                document_uuid,
                DocumentStore {
                    source_id,
                    commit,
                    tree,
                },
            );
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_sql::test_sql;

    /// One slow search must not hold up the rest of the page: reads are
    /// answered side by side, each of the index as it was when it began.
    #[tokio::test]
    async fn reads_run_side_by_side_each_of_its_own_state() {
        let dir = tempfile::tempdir().unwrap();
        let root = Arc::new(dir.path().to_path_buf());
        let writer =
            datalib_etl_render::grid_index::open_index(&datalib_core::layout::grid_index_db(&root))
                .await
                .unwrap();
        let repo = DoltRepo::open(root).await.unwrap();

        let mut held = Vec::new();
        for n in 0..READS_AT_ONCE {
            let read = tokio::time::timeout(std::time::Duration::from_secs(20), repo.pinned())
                .await
                .unwrap_or_else(|_| panic!("read {n} waited for the ones before it"))
                .unwrap()
                .expect("the index is made");
            held.push(read);
            test_sql!("UPDATE store_generation SET generation = generation + 1")
                .query()
                .execute(&writer)
                .await
                .unwrap();
        }

        let mut seen = BTreeSet::new();
        for at in &mut held {
            let now = datalib_pin::generation(&mut *at.tx).await.unwrap();
            assert_eq!(now.as_ref(), Some(&at.commit), "a read's state moved");
            seen.insert(at.commit.clone());
        }
        assert_eq!(seen.len(), held.len(), "each began after another write");
    }
}
