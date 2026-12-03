//! `DoltRepo` — production [`IndexRepo`](crate::repo::IndexRepo) backed
//! by a `sqlx::SqlitePool` against the grid index on disk. Every request
//! reads inside one read transaction, so it sees one state of the index
//! (`docs/dev/grid_rows.md` § "Consumer side").

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use sqlx::sqlite::SqlitePool;
use sqlx::Row;

use crate::at_node::Arms;
use crate::db::{build_where, matching_sql, vals_holding, ChatMeta, KEPT_DOCUMENTS, KEPT_ROWS};
use crate::group::{
    group_sql, like_pattern, values_sql, where_within, GroupCount, Grouping, Within, MAX_GROUPS,
    MAX_VALUES,
};
use crate::hits::GridRowRef;
use crate::places::{self, Key, Parent, Place, PlacesPage};
use crate::problems::{Ids, ProblemsQuery};
use crate::query::ParsedQuery;
use crate::repo::{
    DocRow, DocumentStore, EdgeRowOut, IndexRepo, Listing, LocatedProblem, MapDocRow,
};
use crate::search::SearchRow;
use crate::sort::{default_order, order_by, Sort};
use datalib_contact_schema::{ContactKind, NormalizedContact, Seen};
use datalib_core::repo::RepoError;
use datalib_handle::Handle;
use datalib_pin::open_reader;
use datalib_query::table::{Column, SearchTable};
use datalib_schema::edges::EdgeRow;
use datalib_schema::grid_rows::GridRowColumn;
use datalib_schema::problems::{ProblemRow, ProblemRowColumn, ScopeKind};
use datalib_sql::{sql, sql_id, Sql};

/// The rows of one document, by the index the grid's document lookups
/// use, with the source each is from.
const DOCUMENT_ROWS_SQL: Sql = sql!(
    "unified_grid_and_search_index.list_rows_of_document",
    "SELECT uuid, source_id FROM grid_rows INDEXED BY grid_rows_by_document \
     WHERE document_uuid = ?"
);

/// SQLite/doltlite-backed implementation of [`IndexRepo`].
pub struct DoltRepo {
    /// The grid index: `grid_rows`, `documents`, `edges`. The
    /// `unified_grid_and_search_index` step is its only writer, and this handle cannot be
    /// a second one: it is opened `read_only`, and only once the file
    /// exists — a root that has never synced has none, and a reader must
    /// not be the thing that creates it. Filled on first use and kept: a
    /// table the step commits later is there in the next transaction.
    pool: tokio::sync::Mutex<Option<Reader>>,
    db_path: PathBuf,
    root: Arc<PathBuf>,
    /// What the reader's connection holds of every step's problems, for
    /// the problems grid.
    problems: tokio::sync::Mutex<ProblemsCache>,
}

/// The pool of one read-only connection and the grid index file it
/// opened, by inode. A file rebuilt — a reset, an index in a new shape —
/// is a new file under the old name, and a connection reads the old one
/// until it is noticed.
struct Reader {
    pool: SqlitePool,
    grid: u64,
    /// Which reader this is, so that what was kept on an earlier one's
    /// connection is not taken for this one's.
    generation: u64,
}

static NEXT_READER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Every step's problems as the reader's connection holds them, in
/// `temp.step_problems`, one source (group) at a time: the problems grid
/// reads them there, joined with the index. A group's rows are replaced
/// only when one of its stores has moved since they were read, so a
/// request whose stores are as they were reads none of them. A
/// temporary table belongs to one connection, and the reader has one.
#[derive(Default)]
struct ProblemsCache {
    /// The [`Reader::generation`] whose connection holds the table.
    generation: Option<u64>,
    groups: std::collections::BTreeMap<String, GroupRead>,
}

/// What one group's stores looked like when its rows were read, and what
/// of them could not be read.
struct GroupRead {
    fingerprint: Vec<(String, datalib_step_problems::Fingerprint)>,
    unread: Vec<StepUnread>,
}

struct StepUnread {
    step_id: String,
    unread: Vec<String>,
    other_shape: Vec<PathBuf>,
}

impl datalib_step_problems::Unread for StepUnread {
    fn step_id(&self) -> &str {
        &self.step_id
    }
    fn unread(&self) -> &[String] {
        &self.unread
    }
    fn other_shape(&self) -> &[PathBuf] {
        &self.other_shape
    }
}

/// The column of `temp.step_problems` beside the problems table's own:
/// the group whose stores the row was read from.
const CACHED_GROUP: &str = "cached_group";

/// One request's read of the index: a transaction on the read-only
/// connection, so every query in it sees the same commit. Dropping it
/// ends the transaction.
struct At {
    tx: sqlx::Transaction<'static, sqlx::Sqlite>,
    commit: String,
    grid_rows: &'static str,
    documents: &'static str,
    edges: &'static str,
    problems: &'static str,
}

/// The rows `uuids` name, in that order, read inside `at`'s snapshot; one
/// the snapshot lacks is left out.
async fn rows_in(at: &mut At, uuids: &[String]) -> Result<Vec<SearchRow>, RepoError> {
    let mut by_uuid: std::collections::HashMap<String, SearchRow> =
        std::collections::HashMap::with_capacity(uuids.len());
    for chunk in uuids.chunks(LOOKUP_CHUNK) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let sql = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.read_rows_by_uuid"),
            format!(
                "SELECT {} FROM {} WHERE uuid IN ({placeholders})",
                search_row_select(),
                at.grid_rows
            ),
        );
        let mut query = sql.query();
        for u in chunk {
            query = query.bind(u);
        }
        let rows = query
            .fetch_all(&mut *at.tx)
            .await
            .map_err(|e| RepoError::Internal(e.to_string()))?;
        for r in rows {
            let row = search_row_from(&r);
            by_uuid.insert(row.uuid.clone(), row);
        }
    }
    add_contact_handles(at, by_uuid.values_mut()).await?;
    add_subject_people(at, by_uuid.values_mut()).await?;
    let docs: Vec<String> = by_uuid
        .values()
        .filter_map(|r| r.document_uuid.clone())
        .collect();
    let titles = at.document_titles(&docs).await?;
    for row in by_uuid.values_mut() {
        row.document_title = row
            .document_uuid
            .as_ref()
            .and_then(|d| titles.get(d).cloned());
    }
    Ok(uuids.iter().filter_map(|u| by_uuid.remove(u)).collect())
}

/// Each record of a person holding one of the handles in the JSON array
/// `?1`.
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

/// Every full number a source knows that ends in one of the last digits
/// in the JSON array `?1`.
pub const FULL_NUMBERS_SQL: Sql = sql!(
    "unified_grid_and_search_index.list_full_numbers_by_last_digits",
    "\
    SELECT DISTINCT handle FROM contact_record_handles \
      INDEXED BY contact_record_handles_by_last_digits \
     WHERE substr(handle, 1, 4) = 'tel:' \
       AND substr(handle, -7) IN (SELECT value FROM json_each(?1)) \
     ORDER BY handle"
);

/// The record of each contact's own page in the JSON array `?1`, by the
/// page's id.
pub const CONTACT_PAGES_SQL: Sql = sql!(
    "unified_grid_and_search_index.list_people_of_contact_pages",
    "\
    SELECT g.uuid AS handle, r.record_id, r.source_id, r.contact_json \
      FROM grid_rows g \
      JOIN document_contacts d ON d.document_uuid = g.document_uuid \
      JOIN contact_records r ON r.record_id = d.record_id \
     WHERE g.uuid IN (SELECT value FROM json_each(?1)) \
       AND g.uuid = g.document_uuid AND g.contact IS NOT NULL"
);

/// Each record in the JSON array `?1`: what its first name is credited
/// with, which is the grid's rows its handles wrote in each document that
/// carries it and at least one for a document they wrote nothing in; and
/// whether a contact's own page carries it.
pub const RECORD_WEIGHTS_SQL: Sql = sql!(
    "unified_grid_and_search_index.weigh_people",
    "\
    SELECT d.record_id, \
           SUM(MAX(1, (SELECT count(*) FROM contact_record_handles h \
                         JOIN grid_rows g INDEXED BY grid_rows_by_author \
                           ON g.author_handle = h.handle AND g.source_id = r.source_id \
                          AND g.document_uuid = d.document_uuid \
                        WHERE h.record_id = d.record_id))) AS credit, \
           MAX(d.is_own_card) AS about \
      FROM document_contacts d INDEXED BY document_contacts_by_record \
      JOIN contact_records r ON r.record_id = d.record_id \
     WHERE d.record_id IN (SELECT value FROM json_each(?1)) \
     GROUP BY d.record_id"
);

/// How many rows each handle in the JSON array `?1` wrote in each source
/// in `?2`, and its newest: the one count of what someone wrote, which
/// `from:` finds too.
pub const AUTHORED_SQL: Sql = sql!(
    "unified_grid_and_search_index.count_rows_by_author",
    "\
    SELECT author_handle, source_id, count(*) AS n, MAX(created_at_utc) AS last_at \
      FROM grid_rows INDEXED BY grid_rows_by_author \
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
      FROM grid_rows INDEXED BY grid_rows_by_author \
     WHERE author_handle > '' \
     GROUP BY author_handle, author"
);

#[derive(sqlx::FromRow)]
struct PersonRecord {
    handle: String,
    record_id: i64,
    source_id: String,
    contact_json: String,
}

/// A record as read, its person parsed.
struct Read {
    handle: String,
    record_id: i64,
    contact: NormalizedContact,
}

fn json_array(values: &[String]) -> Result<String, RepoError> {
    serde_json::to_string(values)
        .map_err(|e| RepoError::Internal(format!("encode a set of values: {e}")))
}

/// Each row in a conversation named by its people gets them, read from
/// its document's `subject` terms, with the name this conversation knows
/// each handle by and how much they wrote, the most active first.
async fn add_subject_people<'r>(
    at: &mut At,
    rows: impl Iterator<Item = &'r mut SearchRow>,
) -> Result<(), RepoError> {
    let mut by_doc: std::collections::HashMap<String, Vec<&'r mut SearchRow>> =
        std::collections::HashMap::new();
    for row in rows.filter(|r| r.contact.is_none()) {
        if let Some(doc) = row.document_uuid.clone() {
            by_doc.entry(doc).or_default().push(row);
        }
    }
    if by_doc.is_empty() {
        return Ok(());
    }
    let docs: Vec<&String> = by_doc.keys().collect();
    let wanted = serde_json::to_string(&docs)
        .map_err(|e| RepoError::Internal(format!("encode documents: {e}")))?;
    let found: Vec<(String, String, Option<String>, Option<i64>)> = match sql!(
        "unified_grid_and_search_index.list_subject_people",
        // A document's own row has the document's uuid, and its members
        // are its people. One with no handle is known by the name shown,
        // which is then its value rather than a name beside it.
        "SELECT g.uuid, coalesce(p.handle, p.name) AS person, \
                MAX(p.name) FILTER (WHERE p.handle IS NOT NULL), \
                (SELECT count(*) FROM grid_rows a INDEXED BY grid_rows_by_author \
                  WHERE a.author_handle = p.handle \
                    AND a.source_id = g.source_id AND a.document_uuid = g.uuid) \
           FROM grid_rows g \
           JOIN row_people p INDEXED BY row_people_by_row ON p.row_id = g.rowid \
          WHERE g.uuid IN (SELECT value FROM json_each(?2)) AND p.role = ?1 \
          GROUP BY g.uuid, person"
    )
    .query_as()
    .bind(datalib_schema::row_people::PersonRole::Member.as_str())
    .bind(wanted)
    .fetch_all(&mut *at.tx)
    .await
    {
        Ok(found) => found,
        Err(e) => return Err(RepoError::Internal(format!("read subject people: {e}"))),
    };
    let mut people: std::collections::HashMap<String, Vec<crate::search::SubjectPerson>> =
        std::collections::HashMap::new();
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
    for (doc, mut named) in people {
        named.sort_by(|a, b| b.items.cmp(&a.items).then_with(|| a.value.cmp(&b.value)));
        for row in by_doc.get_mut(&doc).into_iter().flatten() {
            row.subject_people = named.clone();
        }
    }
    Ok(())
}

/// Each contact's own row gets the handles its document's contact
/// carries, so the Contact cell can be a chip by any of them, and its
/// page where that contact is a person.
async fn add_contact_handles<'r>(
    at: &mut At,
    rows: impl Iterator<Item = &'r mut SearchRow>,
) -> Result<(), RepoError> {
    let mut contacts: std::collections::HashMap<String, Vec<&'r mut SearchRow>> =
        std::collections::HashMap::new();
    for row in rows.filter(|r| r.contact.is_some()) {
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
        "SELECT d.document_uuid, r.contact_json ->> '$.kind', h.handle FROM document_contacts d \
           JOIN contact_records r ON r.record_id = d.record_id \
           LEFT JOIN contact_record_handles h ON h.record_id = d.record_id \
          WHERE d.document_uuid IN (SELECT value FROM json_each(?)) \
          ORDER BY d.document_uuid, h.handle"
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
            row.contact_handles.extend(handle.clone());
            if person && row.uuid == doc {
                row.contact_page = Some(doc.clone());
            }
        }
    }
    Ok(())
}

/// The `grid_rows` columns every [`SearchRow`] is built from. One
/// constant because every read of a search's rows selects exactly the
/// same set through [`search_row_from`]; two hand-kept lists drifted for
/// as long as they existed.
const SEARCH_ROW_COLUMNS: &[GridRowColumn] = {
    use GridRowColumn as G;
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
        G::Contact,
        G::Email,
        G::Phone,
        G::Account,
        G::Project,
        G::OrgUuid,
        G::OrgName,
        G::Channel,
        G::ConversationName,
        G::ConversationUuid,
        G::DocumentUuid,
        G::MessageIndex,
        G::Preview,
        G::SourceUrl,
        G::NotionPageUuid,
        G::UpstreamId,
        G::UpstreamEntityKind,
        G::SourceId,
        G::ByteSize,
        G::ItemCount,
        G::Image,
        G::DiffStatus,
        G::DiffChangedColumns,
    ]
};

fn search_row_select() -> String {
    let names: Vec<&str> = SEARCH_ROW_COLUMNS.iter().map(|c| c.as_str()).collect();
    names.join(", ")
}

/// What `ordered_uuids` runs, with its parameters.
pub fn listing_sql(q: &ParsedQuery, sort: &[Sort], within: &[Within]) -> (String, Vec<String>) {
    ordered_sql("grid_rows", q, sort, within)
}

/// The primary keys of the rows `q` keeps in `table` (the pinned name of
/// `C`'s table), in `sort`'s order or the table's own, with its
/// parameters.
fn ordered_sql<C: Column>(
    table: &str,
    q: &ParsedQuery<C>,
    sort: &[Sort<C>],
    within: &[Within<C>],
) -> (String, Vec<String>) {
    ordered_sql_where(table, where_within(q, within), sort)
}

/// [`ordered_sql`] over a `WHERE` already built.
fn ordered_sql_where<C: Column>(
    table: &str,
    (where_sql, params): (String, Vec<String>),
    sort: &[Sort<C>],
) -> (String, Vec<String>) {
    let order = order_by(sort).unwrap_or_else(default_order::<C::Table>);
    let key = <C::Table as SearchTable>::PRIMARY_KEY.as_str();
    (
        format!("SELECT {key} FROM {table}{where_sql} ORDER BY {order}"),
        params,
    )
}

/// Rows per `uuid IN (…)` lookup, well under SQLite's bound-variable
/// limit however many rows one page asks for.
const LOOKUP_CHUNK: usize = 10_000;

fn search_row_from(r: &sqlx::sqlite::SqliteRow) -> SearchRow {
    use GridRowColumn as G;
    let kind: String = r.try_get(G::Kind.as_str()).unwrap_or_default();
    let author: String = r.try_get(G::Author.as_str()).unwrap_or_default();
    let provider: Option<String> = r.try_get(G::Provider.as_str()).ok().flatten();
    SearchRow {
        uuid: r.try_get(G::Uuid.as_str()).unwrap_or_default(),
        conversation_uuid: r.try_get(G::ConversationUuid.as_str()).unwrap_or_default(),
        document_uuid: r
            .try_get::<Option<String>, _>("document_uuid")
            .ok()
            .flatten(),
        message_index: r
            .try_get::<Option<i64>, _>("message_index")
            .ok()
            .flatten()
            .map(|n| n as usize),
        snippet: r.try_get(G::Preview.as_str()).unwrap_or_default(),
        sender: author.clone(),
        created_at: r.try_get::<Option<String>, _>("created_at").ok().flatten(),
        modified_at: r.try_get::<Option<String>, _>("modified_at").ok().flatten(),
        touched_at: r.try_get::<Option<String>, _>("touched_at").ok().flatten(),
        is_document: r
            .try_get::<bool, _>(G::IsDocument.as_str())
            .unwrap_or(false),
        conversation_name: r.try_get(G::ConversationName.as_str()).unwrap_or_default(),
        project: r.try_get(G::Project.as_str()).unwrap_or_default(),
        account: r.try_get(G::Account.as_str()).unwrap_or_default(),
        org_uuid: r.try_get(G::OrgUuid.as_str()).unwrap_or_default(),
        org_name: r.try_get(G::OrgName.as_str()).unwrap_or_default(),
        source: r.try_get(G::SourceLabel.as_str()).unwrap_or_default(),
        provider: provider.clone().unwrap_or_default(),
        source_ref: None,
        source_id: r
            .try_get::<Option<String>, _>("source_id")
            .ok()
            .flatten()
            .unwrap_or_default(),
        kind,
        author,
        author_handle: r
            .try_get::<Option<String>, _>(G::AuthorHandle.as_str())
            .ok()
            .flatten(),
        author_ref: None,
        contact: r
            .try_get::<Option<String>, _>(G::Contact.as_str())
            .ok()
            .flatten(),
        email: r
            .try_get::<Option<String>, _>(G::Email.as_str())
            .ok()
            .flatten(),
        phone: r
            .try_get::<Option<String>, _>(G::Phone.as_str())
            .ok()
            .flatten(),
        contact_handles: Vec::new(),
        contact_page: None,
        contact_ref: None,
        subject_people: Vec::new(),
        subject_ref: Vec::new(),
        document_title: None,
        document_ref: None,
        author_term: None,
        channel: r.try_get(G::Channel.as_str()).unwrap_or_default(),
        source_url: r.try_get(G::SourceUrl.as_str()).unwrap_or_default(),
        notion_page_uuid: r.try_get(G::NotionPageUuid.as_str()).unwrap_or_default(),
        upstream_id: r.try_get(G::UpstreamId.as_str()).unwrap_or_default(),
        upstream_entity_kind: r
            .try_get(G::UpstreamEntityKind.as_str())
            .unwrap_or_default(),
        byte_size: r.try_get::<Option<i64>, _>("byte_size").ok().flatten(),
        item_count: r.try_get::<Option<i64>, _>("item_count").ok().flatten(),
        diff_status: r.try_get::<Option<String>, _>("diff_status").ok().flatten(),
        diff_changed_columns: r
            .try_get::<Option<String>, _>("diff_changed_columns")
            .ok()
            .flatten(),
        image: r
            .try_get::<Option<String>, _>(G::Image.as_str())
            .ok()
            .flatten(),
        score: None,
        link: None,
    }
}

impl DoltRepo {
    /// `columns` of every row in a document the structured terms of `q`
    /// match. `columns` is a literal at every caller.
    async fn matching(
        &self,
        q: &ParsedQuery,
        columns: &'static str,
    ) -> Result<Vec<sqlx::sqlite::SqliteRow>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        let q = at.read_at(q).await?;
        let (sql, params) = matching_sql(at.grid_rows, columns, &q);
        // Audited: as `search` — a literal table name, literal columns, a
        // literal index name and `build_where`'s static column names;
        // every value is bound.
        let mut query = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.list_rows_matching"),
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
            root,
            problems: Default::default(),
        })
    }

    /// The steps the loop has running: their doltlite stores are being
    /// written, so no read here opens them. A record that will not read
    /// is said, and counts as none running.
    async fn writing(&self) -> std::collections::BTreeSet<String> {
        datalib_supervisor_store::record::running(&self.root)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(
                    "could not read which steps are running, so every store is read: {e:#}"
                );
                Default::default()
            })
    }

    /// [`pinned`](Self::pinned), with `problems` every step's problems,
    /// as [`ProblemsCache`] keeps them: a group whose stores moved since
    /// they were read is read again and its rows replaced, before the read
    /// begins. The doltlite stores of a running step are not opened;
    /// its rows are what the last read found
    /// (`datalib_step_problems::of_step_with`). A store that could not be
    /// read is said in the log.
    async fn pinned_problems(&self) -> Result<Option<At>, RepoError> {
        let writing = self.writing().await;
        let mut cache = self.problems.lock().await;
        let Some((mut conn, generation)) = self.acquire().await? else {
            return Ok(None);
        };
        if cache.generation != Some(generation) {
            *cache = ProblemsCache {
                generation: Some(generation),
                ..Default::default()
            };
            create_cached_problems(&mut conn).await?;
        }
        let mut groups: std::collections::BTreeMap<String, Vec<String>> = Default::default();
        for step in datalib_step_problems::step_ids(&self.root) {
            let group = step.split_once('/').map_or(step.as_str(), |(g, _)| g);
            groups
                .entry(group.to_string())
                .or_default()
                .push(step.clone());
        }
        let gone: Vec<String> = cache
            .groups
            .keys()
            .filter(|g| !groups.contains_key(*g))
            .cloned()
            .collect();
        for group in gone {
            replace_cached_group(&mut conn, &group, &[]).await?;
            cache.groups.remove(&group);
        }
        for (group, steps) in groups {
            let fingerprint: Vec<(String, datalib_step_problems::Fingerprint)> = steps
                .iter()
                .map(|step| {
                    let print = datalib_step_problems::fingerprint(
                        &self.root,
                        step,
                        writing.contains(step),
                    );
                    (step.clone(), print)
                })
                .collect();
            if cache
                .groups
                .get(&group)
                .is_some_and(|read| read.fingerprint == fingerprint)
            {
                continue;
            }
            let mut read = Vec::with_capacity(steps.len());
            for step in &steps {
                let mut of =
                    datalib_step_problems::of_step_with(&self.root, step, writing.contains(step))
                        .await;
                let last = std::mem::take(&mut of.as_last_read);
                of.rows.extend(last);
                read.push(of);
            }
            datalib_step_problems::link(&mut read);
            let rows: Vec<&ProblemRow> = read.iter().flat_map(|s| &s.rows).collect();
            replace_cached_group(&mut conn, &group, &rows).await?;
            let unread = read
                .into_iter()
                .map(|s| StepUnread {
                    step_id: s.step_id,
                    unread: s.unread,
                    other_shape: s.other_shape,
                })
                .collect();
            cache.groups.insert(
                group,
                GroupRead {
                    fingerprint,
                    unread,
                },
            );
        }
        let unread: Vec<&StepUnread> = cache.groups.values().flat_map(|g| &g.unread).collect();
        datalib_step_problems::say_unread(&unread);
        drop(cache);
        let Some(mut at) = self.begin(conn).await? else {
            return Ok(None);
        };
        at.problems = "temp.step_problems";
        Ok(Some(at))
    }

    /// The index at the generation it is at now, or `None` while the
    /// `unified_grid_and_search_index` step has yet to create it.
    ///
    /// A transaction on a read-only connection to the WAL file reads one
    /// state of it for every statement, and the writer changes it one
    /// whole source per transaction, so a request never sees a
    /// half-written batch.
    async fn pinned(&self) -> Result<Option<At>, RepoError> {
        let Some((conn, _)) = self.acquire().await? else {
            return Ok(None);
        };
        self.begin(conn).await
    }

    /// The reader's one connection, and which reader it is; `None` while
    /// there is no index file.
    async fn acquire(
        &self,
    ) -> Result<Option<(sqlx::pool::PoolConnection<sqlx::Sqlite>, u64)>, RepoError> {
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
            let pool = open_reader(&self.db_path)
                .await
                .map_err(|e| internal("open the grid index read-only", e))?;
            *slot = Some(Reader {
                pool,
                grid,
                generation: NEXT_READER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            });
        }
        let reader = slot.as_ref().expect("opened above");
        let conn = reader
            .pool
            .acquire()
            .await
            .map_err(|e| internal("acquire the grid index reader", e))?;
        Ok(Some((conn, reader.generation)))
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
            grid_rows: "grid_rows",
            documents: "documents",
            edges: "edges",
            problems: "problems",
        }))
    }
}

/// `temp.step_problems` on the reader's connection: the problems table's
/// own shape, the group each row was read from, and the index a group's
/// rows are replaced by. Made outside any read, so it outlives the
/// request that made it.
async fn create_cached_problems(
    conn: &mut sqlx::pool::PoolConnection<sqlx::Sqlite>,
) -> Result<(), RepoError> {
    let internal = |what: &str, e: sqlx::Error| RepoError::Internal(format!("{what}: {e}"));
    let table = datalib_schema::problems::DDL[0].1.replacen(
        "CREATE TABLE IF NOT EXISTS problems (",
        &format!("CREATE TEMP TABLE IF NOT EXISTS step_problems ({CACHED_GROUP} TEXT NOT NULL, "),
        1,
    );
    if !table.starts_with("CREATE TEMP TABLE") {
        return Err(RepoError::Internal(format!(
            "the problems table's DDL is not the shape this build renames: {}",
            datalib_schema::problems::DDL[0].1
        )));
    }
    // Audited: the problems table's own DDL, its name and one column of
    // ours put in by literals; nothing from data.
    for (what, ddl) in [
        ("make the problems table", table),
        (
            "index it by group",
            format!(
                "CREATE INDEX IF NOT EXISTS temp.step_problems_by_group \
                 ON step_problems ({CACHED_GROUP})"
            ),
        ),
    ] {
        Sql::dynamic(
            sql_id!("unified_grid_and_search_index.create_cached_problems"),
            ddl,
        )
        .query()
        .execute(&mut **conn)
        .await
        .map_err(|e| internal(what, e))?;
    }
    Ok(())
}

/// Make `group`'s rows in `temp.step_problems` be `rows`, in one
/// transaction of their own on the reader's connection.
async fn replace_cached_group(
    conn: &mut sqlx::pool::PoolConnection<sqlx::Sqlite>,
    group: &str,
    rows: &[&ProblemRow],
) -> Result<(), RepoError> {
    use datalib_table::BulkUpsertable;
    let internal = |what: &str, e: sqlx::Error| RepoError::Internal(format!("{what}: {e}"));
    let mut tx = sqlx::Connection::begin(&mut **conn)
        .await
        .map_err(|e| internal("begin replacing a group's problems", e))?;
    sql!(
        "unified_grid_and_search_index.delete_cached_group_problems",
        "DELETE FROM temp.step_problems INDEXED BY step_problems_by_group WHERE cached_group = ?"
    )
    .query()
    .bind(group)
    .execute(&mut *tx)
    .await
    .map_err(|e| internal("drop a group's problems", e))?;
    // The problems table's own one-row INSERT, its table renamed and our
    // column put first, its values repeated once a row.
    let one_row = datalib_table::insert_sql::<ProblemRow>();
    let Some((into, values)) = one_row
        .strip_prefix("INSERT INTO problems (")
        .and_then(|rest| rest.split_once(") VALUES ("))
    else {
        return Err(RepoError::Internal(format!(
            "the problems table's INSERT is not the shape this build extends: {one_row}"
        )));
    };
    let one = format!("(?, {values}");
    // SQLite binds at most 32,766 values in one statement.
    let per_statement = 32_000 / (2 + ProblemRow::TYPED_COLUMNS.len());
    for chunk in rows.chunks(per_statement) {
        let sql = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.insert_cached_problems"),
            format!(
                "INSERT INTO temp.step_problems ({CACHED_GROUP}, {into}) VALUES {}",
                vec![one.as_str(); chunk.len()].join(", ")
            ),
        );
        // Audited: the columns are `ProblemRow`'s associated consts and
        // one literal, the placeholder run sized from the chunk, and
        // every value bound.
        let mut query = sql.query();
        for row in chunk {
            query = row.bind_into(query.bind(group));
        }
        query
            .execute(&mut *tx)
            .await
            .map_err(|e| internal("keep a group's problems", e))?;
    }
    tx.commit()
        .await
        .map_err(|e| internal("commit a group's problems", e))
}

/// The values the search terms of `kinds` hold, holding `held`
/// ([`vals_holding`]'s clause, its value bound first) or, `by_name`, a
/// handle seen under a name holding one bound `LIKE` pattern, among the
/// rows `where_sql` keeps in `grid_rows` (its values bound after those):
/// each with how many rows hold it, most first.
pub fn term_values_sql(
    grid_rows: &str,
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
        format!(" AND t.row_id IN (SELECT rowid FROM {grid_rows}{where_sql})")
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
    /// The records `sql` reads for the strings in `of`.
    async fn person_records(&mut self, sql: Sql, of: &[String]) -> Result<Vec<Read>, RepoError> {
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
                Ok(Read {
                    handle: row.handle,
                    record_id: row.record_id,
                    contact,
                })
            })
            .collect()
    }

    /// What the grid's rows say of `records`: each one's credit and whether
    /// a contact's page carries it, and how much each of their handles
    /// wrote in their source.
    async fn weigh(
        &mut self,
        records: Vec<Vec<Read>>,
    ) -> Result<(Vec<Vec<crate::people::HandleRow>>, crate::people::Authored), RepoError> {
        use std::collections::{BTreeSet, HashMap};
        let all = || records.iter().flatten();
        fn encode<T: serde::Serialize>(values: &BTreeSet<T>) -> Result<String, RepoError> {
            serde_json::to_string(values).map_err(|e| RepoError::Internal(format!("encode: {e}")))
        }
        let ids: BTreeSet<i64> = all().map(|r| r.record_id).collect();
        let weights: HashMap<i64, (i64, bool)> = RECORD_WEIGHTS_SQL
            .query_as::<(i64, i64, bool)>()
            .bind(encode(&ids)?)
            .fetch_all(&mut *self.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("weigh people: {e}")))?
            .into_iter()
            .map(|(id, credit, about)| (id, (credit, about)))
            .collect();
        let handles: BTreeSet<String> = all()
            .flat_map(|r| &r.contact.handles)
            .filter_map(|h| h.handle.as_ref().map(|h| h.as_str().to_string()))
            .collect();
        let sources: BTreeSet<String> = all().map(|r| r.contact.source_id.clone()).collect();
        let wrote: Vec<(String, String, i64, Option<String>)> = AUTHORED_SQL
            .query_as()
            .bind(encode(&handles)?)
            .bind(encode(&sources)?)
            .fetch_all(&mut *self.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("count what people wrote: {e}")))?;
        let authored: crate::people::Authored = wrote
            .into_iter()
            .map(|(handle, source, n, last_at)| {
                let items = n.max(0) as u64;
                ((handle, source), Seen { items, last_at })
            })
            .collect();
        let rows = records
            .into_iter()
            .map(|set| {
                set.into_iter()
                    .map(|r| {
                        let (credit, about) =
                            weights.get(&r.record_id).copied().unwrap_or((0, false));
                        crate::people::HandleRow {
                            handle: r.handle,
                            credit: credit.max(0) as u64,
                            about,
                            contact: r.contact,
                        }
                    })
                    .collect()
            })
            .collect();
        Ok((rows, authored))
    }

    /// Every full number a source knows ending in one of `last_digits`.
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

    /// `q` with each `at:` told what puts a row there, read at this commit.
    async fn read_at<'q>(
        &mut self,
        q: &'q ParsedQuery,
    ) -> Result<std::borrow::Cow<'q, ParsedQuery>, RepoError> {
        let nodes = q.nodes();
        if nodes.is_empty() {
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
        Ok(std::borrow::Cow::Owned(q.clone().with_arms(&read)))
    }

    /// Runs [`ordered_sql`].
    async fn ordered_keys<C: Column>(
        &mut self,
        table: &str,
        q: &ParsedQuery<C>,
        sort: &[Sort<C>],
        within: &[Within<C>],
    ) -> Result<Vec<String>, RepoError> {
        self.keys_where(table, where_within(q, within), sort).await
    }

    /// [`Self::ordered_keys`] over a `WHERE` already built.
    async fn keys_where<C: Column>(
        &mut self,
        table: &str,
        where_params: (String, Vec<String>),
        sort: &[Sort<C>],
    ) -> Result<Vec<String>, RepoError> {
        let (sql, params) = ordered_sql_where(table, where_params, sort);
        // Audited: the table name is a literal on `At`, every column name
        // a column enum's `as_str`, and every value bound.
        let mut query = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.list_sorted_keys"),
            sql,
        )
        .query_scalar::<String>();
        for p in &params {
            query = query.bind(p);
        }
        query
            .fetch_all(&mut *self.tx)
            .await
            .map_err(|e| RepoError::Internal(e.to_string()))
    }

    /// The groups of the rows `where_sql` keeps in `table`, at most
    /// [`MAX_GROUPS`] of them, and whether there were more.
    async fn group_keys<C: Column>(
        &mut self,
        table: &str,
        where_sql: &str,
        params: &[String],
        by: &[C],
    ) -> Result<(Vec<GroupKey>, bool), RepoError> {
        let sql = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.list_group_keys"),
            group_sql(table, where_sql, by),
        );
        // Audited: as `ordered_keys`.
        let mut query = sql.query();
        for p in params {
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

    /// The values `column` takes among the rows `where_sql` keeps in
    /// `table` that hold `typed`, most rows first.
    async fn value_counts<C: Column>(
        &mut self,
        table: &str,
        where_sql: &str,
        params: &[String],
        column: C,
        typed: &str,
    ) -> Result<Vec<(String, u64)>, RepoError> {
        let sql = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.count_column_values"),
            values_sql(table, where_sql, column),
        );
        // Audited: as `ordered_keys`; the column is a `&'static str`.
        let mut query = sql.query();
        for p in params {
            query = query.bind(p);
        }
        let rows = match query
            .bind(like_pattern(typed))
            .fetch_all(&mut *self.tx)
            .await
        {
            Ok(rows) => rows,
            Err(e) => return Err(RepoError::Internal(e.to_string())),
        };
        Ok(rows
            .iter()
            .map(|r| (r.get::<String, _>(0), r.get::<i64, _>(1) as u64))
            .collect())
    }

    /// The problems `keys` name, in that order; one the snapshot lacks is
    /// left out.
    async fn problems_in(&mut self, keys: &[String]) -> Result<Vec<ProblemRow>, RepoError> {
        let mut by_key: std::collections::HashMap<String, ProblemRow> =
            std::collections::HashMap::with_capacity(keys.len());
        for chunk in keys.chunks(LOOKUP_CHUNK) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let where_sql = format!(" WHERE problem_uuid IN ({placeholders})");
            for row in self.problem_rows(&where_sql, chunk, chunk.len()).await? {
                by_key.insert(row.problem_uuid.clone(), row);
            }
        }
        Ok(keys.iter().filter_map(|k| by_key.remove(k)).collect())
    }

    /// `rows`, each with the document it is about.
    async fn located(&mut self, rows: Vec<ProblemRow>) -> Result<Vec<LocatedProblem>, RepoError> {
        let items: Vec<String> = rows
            .iter()
            .filter(|r| r.scope_kind == ScopeKind::Entity)
            .filter_map(|r| r.item_uuid.clone())
            .collect();
        let documents = self.documents_of(&items).await?;
        let located: Vec<(ProblemRow, Option<String>)> = rows
            .into_iter()
            .map(|row| {
                let document_uuid = match row.scope_kind {
                    ScopeKind::Markdown => Some(row.scope_key.clone()),
                    ScopeKind::Entity => row
                        .item_uuid
                        .as_ref()
                        .and_then(|item| documents.get(item).cloned()),
                };
                (row, document_uuid)
            })
            .collect();
        let docs: Vec<String> = located.iter().filter_map(|(_, d)| d.clone()).collect();
        let titles = self.document_titles(&docs).await?;
        Ok(located
            .into_iter()
            .map(|(row, document_uuid)| LocatedProblem {
                document_title: document_uuid.as_ref().and_then(|d| titles.get(d).cloned()),
                row,
                document_uuid,
            })
            .collect())
    }

    /// The title of each of `documents` that has one: its document row's.
    async fn document_titles(
        &mut self,
        documents: &[String],
    ) -> Result<std::collections::HashMap<String, String>, RepoError> {
        if documents.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let wanted = serde_json::to_string(documents)
            .map_err(|e| RepoError::Internal(format!("encode documents: {e}")))?;
        let sql = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.read_document_titles"),
            format!(
                "SELECT document_uuid, conversation_name FROM {} \
             INDEXED BY grid_rows_by_document \
             WHERE document_uuid IN (SELECT value FROM json_each(?)) \
               AND is_document = 1 \
               AND conversation_name IS NOT NULL AND conversation_name != ''",
                self.grid_rows
            ),
        );
        // Audited: the table name is a literal; the uuids are one bound array.
        match sql
            .query_as::<(String, String)>()
            .bind(wanted)
            .fetch_all(&mut *self.tx)
            .await
        {
            Ok(rows) => Ok(rows.into_iter().collect()),
            Err(e) => Err(RepoError::Internal(format!("read document titles: {e}"))),
        }
    }

    /// The document each of `uuids` is a row of, for the ones the
    /// snapshot holds.
    async fn documents_of(
        &mut self,
        uuids: &[String],
    ) -> Result<std::collections::HashMap<String, String>, RepoError> {
        let mut out = std::collections::HashMap::with_capacity(uuids.len());
        for chunk in uuids.chunks(LOOKUP_CHUNK) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let sql = Sql::dynamic(
                sql_id!("unified_grid_and_search_index.find_documents_of_rows"),
                format!(
                    "SELECT uuid, document_uuid FROM {} \
                 WHERE uuid IN ({placeholders}) AND document_uuid IS NOT NULL",
                    self.grid_rows
                ),
            );
            // Audited: the table name is a literal; a placeholder run
            // sized from the chunk, every uuid bound.
            let mut query = sql.query_as::<(String, String)>();
            for u in chunk {
                query = query.bind(u);
            }
            match query.fetch_all(&mut *self.tx).await {
                Ok(rows) => out.extend(rows),
                Err(e) => return Err(RepoError::Internal(e.to_string())),
            }
        }
        Ok(out)
    }

    /// `SELECT * FROM problems` in this read, with the caller's clause,
    /// as typed rows; a row this build cannot parse is an error.
    async fn problem_rows(
        &mut self,
        where_sql: &str,
        params: &[String],
        limit: usize,
    ) -> Result<Vec<ProblemRow>, RepoError> {
        let sql = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.list_problems_newest"),
            format!(
                "SELECT * FROM {}{where_sql} ORDER BY changed_at_utc DESC, problem_uuid LIMIT ?",
                self.problems
            ),
        );
        // Audited: the table name is a literal; `where_sql` splices only
        // column names from a column enum's `as_str`, or literals, and
        // binds every value.
        let mut query = sql.query();
        for p in params {
            query = query.bind(p.clone());
        }
        let rows = query
            .bind(limit as i64)
            .fetch_all(&mut *self.tx)
            .await
            .map_err(|e| RepoError::Internal(e.to_string()))?;
        rows.iter()
            .map(ProblemRow::from_row)
            .collect::<anyhow::Result<Vec<_>>>()
            .map_err(|e| RepoError::Internal(format!("{e:#}")))
    }
}

#[async_trait]
impl IndexRepo for DoltRepo {
    async fn head(&self) -> Result<Option<String>, RepoError> {
        Ok(self.pinned().await?.map(|at| at.commit))
    }

    async fn places(
        &self,
        parent: &Parent,
        after: &Key,
        limit: usize,
    ) -> Result<PlacesPage, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(PlacesPage::default());
        };
        // Audited: `level_sql` is built from literals alone; every value
        // is bound.
        let read: Result<Vec<Place>, _> = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.list_places_under"),
            places::level_sql(parent),
        )
        .query_as()
        .bind(parent.bound())
        .bind(&after.sort_key)
        .bind(&after.uuid)
        .bind((limit + 1) as i64)
        .fetch_all(&mut *at.tx)
        .await;
        match read {
            Ok(read) => Ok(places::page(read, limit, at.commit)),
            Err(e) => Err(RepoError::Internal(format!(
                "list the places in {parent:?}: {e}"
            ))),
        }
    }

    async fn node(&self, uuid: &str) -> Result<Option<places::Node>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(None);
        };
        places::NODE_SQL
            .query_as()
            .bind(uuid)
            .fetch_optional(&mut *at.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("read the node {uuid}: {e}")))
    }

    async fn ancestors(&self, uuid: &str) -> Result<Vec<places::Ancestor>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        places::ANCESTORS_SQL
            .query_as()
            .bind(uuid)
            .fetch_all(&mut *at.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("read the nodes above {uuid}: {e}")))
    }

    async fn said_by_sources(
        &self,
        documents: &[String],
        rows: &[String],
    ) -> Result<Vec<crate::source_said::SourceSaid>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        let json = |v: &[String]| serde_json::Value::from(v.to_vec()).to_string();
        let found: Vec<(i64, String, String)> = crate::source_said::SOURCE_SAID_SQL
            .query_as()
            .bind(json(documents))
            .bind(json(rows))
            .bind(crate::source_said::kind_codes())
            .fetch_all(&mut *at.tx)
            .await
            .map_err(|e| RepoError::Internal(format!("read what the sources said: {e}")))?;
        Ok(found
            .into_iter()
            .filter_map(|(kind, value, source)| crate::source_said::said_of(kind, value, source))
            .collect())
    }

    async fn sources_with_places(&self) -> Result<Vec<String>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        match places::SOURCES_WITH_PLACES_SQL
            .query_scalar()
            .fetch_all(&mut *at.tx)
            .await
        {
            Ok(sources) => Ok(sources),
            Err(e) => Err(RepoError::Internal(format!(
                "list the sources that hold places: {e}"
            ))),
        }
    }

    async fn source_ids(&self) -> Result<Vec<String>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        // Audited: `grid_rows` is a literal table name.
        let query = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.list_source_ids"),
            format!("SELECT DISTINCT source_id FROM {}", at.grid_rows),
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
        let uuids = at.ordered_keys("grid_rows", &q, sort, within).await?;
        Ok(Listing {
            uuids,
            at: Some(at.commit),
        })
    }

    async fn count_after(
        &self,
        q: &ParsedQuery,
        within: &[Within],
        column: GridRowColumn,
        utc: &str,
    ) -> Result<usize, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(0);
        };
        let q = at.read_at(q).await?;
        let (where_sql, mut params) = where_within(&q, within);
        let joiner = if where_sql.is_empty() {
            " WHERE"
        } else {
            " AND"
        };
        params.push(utc.to_string());
        // Audited: the table name is a literal on `At`, every column name
        // a column enum's `as_str`, and every value bound.
        let sql = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.count_rows_after"),
            format!(
                "SELECT count(*) FROM {}{where_sql}{joiner} {} > ?",
                at.grid_rows,
                column.as_str()
            ),
        );
        let mut query = sql.query_scalar::<i64>();
        for p in &params {
            query = query.bind(p);
        }
        match query.fetch_one(&mut *at.tx).await {
            Ok(n) => Ok(usize::try_from(n).unwrap_or(0)),
            Err(e) => Err(RepoError::Internal(e.to_string())),
        }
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
                "SELECT uuid FROM {}{where_sql}{joiner} uuid IN (SELECT value FROM json_each(?)){}",
                at.grid_rows,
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
        by: &[GridRowColumn],
        among: Option<&[String]>,
    ) -> Result<Grouping, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Grouping::default());
        };
        let q = at.read_at(q).await?;
        let (mut where_sql, mut params) = where_within(&q, &[]);
        if let Some(uuids) = among {
            let joiner = if where_sql.is_empty() {
                " WHERE"
            } else {
                " AND"
            };
            where_sql = format!("{where_sql}{joiner} uuid IN (SELECT value FROM json_each(?))");
            params.push(
                serde_json::to_string(uuids)
                    .map_err(|e| RepoError::Internal(format!("encode uuids: {e}")))?,
            );
        }
        let (keys, truncated) = at.group_keys(at.grid_rows, &where_sql, &params, by).await?;
        let sample_uuids: Vec<String> = keys.iter().map(|(_, _, uuid)| uuid.clone()).collect();
        // In the same snapshot as the counts, so every group's newest row
        // is there and the samples line up with the groups one for one.
        let samples = rows_in(&mut at, &sample_uuids).await?;
        Ok(grouping(keys, samples, truncated, at.commit))
    }

    async fn value_counts(
        &self,
        q: &ParsedQuery,
        column: GridRowColumn,
        typed: &str,
    ) -> Result<Vec<(String, u64)>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        let q = at.read_at(q).await?;
        let (where_sql, params) = where_within(&q, &[]);
        at.value_counts(at.grid_rows, &where_sql, &params, column, typed)
            .await
    }

    async fn node_name_counts(
        &self,
        under: crate::under_node::Under,
        typed: &str,
    ) -> Result<Vec<(String, u64)>, RepoError> {
        let (Some(mut at), Some(sql)) = (self.pinned().await?, crate::under_node::names_sql(under))
        else {
            return Ok(Vec::new());
        };
        let mut query = sql.query();
        if let crate::under_node::Under::Key(key) = under {
            query = query.bind(key.as_str());
        }
        let rows = query
            .bind(crate::group::like_pattern(typed))
            .fetch_all(&mut *at.tx)
            .await
            .map_err(|e| RepoError::Internal(e.to_string()))?;
        Ok(rows
            .iter()
            .map(|r| (r.get::<String, _>(0), r.get::<i64, _>(1) as u64))
            .collect())
    }

    async fn term_value_counts(
        &self,
        q: &ParsedQuery,
        kinds: &[u8],
        typed: &str,
        by_name: bool,
    ) -> Result<Vec<(String, u64)>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        if kinds.is_empty() {
            return Ok(Vec::new());
        }
        let q = at.read_at(q).await?;
        let (where_sql, params) = where_within(&q, &[]);
        let (held, needle) = vals_holding("v.val_id", typed);
        let sql = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.count_term_values"),
            term_values_sql(at.grid_rows, &where_sql, kinds, &held, by_name),
        );
        // Audited: the kinds are the enum's codes, the table names are
        // `&'static str`, and every value is bound.
        let mut query = sql.query().bind(needle);
        if by_name {
            query = query.bind(like_pattern(typed));
        }
        for p in &params {
            query = query.bind(p);
        }
        let rows = query
            .fetch_all(&mut *at.tx)
            .await
            .map_err(|e| RepoError::Internal(e.to_string()))?;
        Ok(rows
            .iter()
            .map(|r| (r.get::<String, _>(0), r.get::<i64, _>(1) as u64))
            .collect())
    }

    async fn problem_value_counts(
        &self,
        q: &ProblemsQuery,
        column: ProblemRowColumn,
        typed: &str,
    ) -> Result<Vec<(String, u64)>, RepoError> {
        let Some(mut at) = self.pinned_problems().await? else {
            return Ok(Vec::new());
        };
        let (where_sql, params) = where_within(q, &[]);
        at.value_counts(at.problems, &where_sql, &params, column, typed)
            .await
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
        // Project the per-markdown header fields out of any grid_row
        // that points at this markdown — they're denormalized identically
        // across the rows of a single markdown, so picking the canonical
        // (Chat / Slack Thread / per-provider top-level row) keeps the
        // result deterministic.
        let Some(mut at) = self.pinned().await? else {
            return Ok(None);
        };
        let sql = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.read_chat_meta"),
            format!(
                "SELECT source_id, conversation_name, account, project, channel, \
                    created_at, source_label, source_url, image \
             FROM {} \
             WHERE document_uuid = ? \
             ORDER BY CASE WHEN kind IN ('Chat','Slack Thread') THEN 0 ELSE 1 END \
             LIMIT 1",
                at.grid_rows
            ),
        );
        // Audited: `at.grid_rows` is a literal; the uuid is bound.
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
        let text = |col: &str| r.try_get::<Option<String>, _>(col).ok().flatten();
        Ok(Some(ChatMeta {
            source_id: text("source_id"),
            name: text("conversation_name"),
            account: text("account"),
            project: text("project"),
            channel: text("channel"),
            created_at: text("created_at"),
            source_label: text("source_label"),
            image: text("image"),
            source_url: text("source_url"),
        }))
    }

    async fn problem_keys(
        &self,
        q: &ProblemsQuery,
        ids: &Ids,
        sort: &[Sort<ProblemRowColumn>],
        within: &[Within<ProblemRowColumn>],
    ) -> Result<Listing, RepoError> {
        let Some(mut at) = self.pinned_problems().await? else {
            return Ok(Listing::default());
        };
        let uuids = at
            .keys_where(at.problems, ids.narrow(where_within(q, within)), sort)
            .await?;
        Ok(Listing {
            uuids,
            at: Some(at.commit),
        })
    }

    async fn problems_by_keys(&self, keys: &[String]) -> Result<Vec<LocatedProblem>, RepoError> {
        let Some(mut at) = self.pinned_problems().await? else {
            return Ok(Vec::new());
        };
        let rows = at.problems_in(keys).await?;
        at.located(rows).await
    }

    async fn problem_groups(
        &self,
        q: &ProblemsQuery,
        ids: &Ids,
        by: &[ProblemRowColumn],
    ) -> Result<Grouping<LocatedProblem>, RepoError> {
        let Some(mut at) = self.pinned_problems().await? else {
            return Ok(Grouping::default());
        };
        let (where_sql, params) = ids.narrow(where_within(q, &[]));
        let (keys, truncated) = at.group_keys(at.problems, &where_sql, &params, by).await?;
        let sample_keys: Vec<String> = keys.iter().map(|(_, _, key)| key.clone()).collect();
        let samples = at.problems_in(&sample_keys).await?;
        let samples = at.located(samples).await?;
        Ok(grouping(keys, samples, truncated, at.commit))
    }

    async fn document_problems(&self, document_uuid: &str) -> Result<Vec<ProblemRow>, RepoError> {
        // The document's rows, and the source that rendered them, whose
        // stores alone are opened.
        let rows: Vec<(String, Option<String>)> = {
            let Some(mut at) = self.pinned().await? else {
                return Ok(Vec::new());
            };
            DOCUMENT_ROWS_SQL
                .query_as()
                .bind(document_uuid)
                .fetch_all(&mut *at.tx)
                .await
                .map_err(|e| RepoError::Internal(format!("read the document's rows: {e}")))?
        };
        let Some(source) = rows.iter().find_map(|(_, s)| s.clone()) else {
            return Ok(Vec::new());
        };
        let items: Vec<String> = rows.into_iter().map(|(uuid, _)| uuid).collect();
        let writing = self.writing().await;
        let found = datalib_step_problems::of_document(
            &self.root,
            &source,
            document_uuid,
            &items,
            &writing,
        )
        .await;
        for why in &found.unread {
            tracing::warn!(source = %source, error = %why, "could not read a document's problems");
        }
        Ok(found.rows)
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
                "SELECT document_uuid, conversation_name AS title, kind, provider, created_at \
             FROM {} \
             WHERE is_document = 1 \
             ORDER BY created_at IS NULL, created_at DESC \
             LIMIT ?",
                at.grid_rows
            ),
        );
        // Audited: `at.grid_rows` is a literal; the limit is bound.
        let rows = match sql.query().bind(limit as i64).fetch_all(&mut *at.tx).await {
            Ok(rows) => rows,
            Err(e) => return Err(RepoError::Internal(e.to_string())),
        };
        Ok(rows
            .into_iter()
            .map(|r| DocRow {
                document_uuid: r.try_get("document_uuid").unwrap_or_default(),
                title: r.try_get("title").ok().flatten(),
                kind: r.try_get("kind").unwrap_or_default(),
                provider: r.try_get("provider").unwrap_or_default(),
                created_at: r.try_get("created_at").ok().flatten(),
            })
            .collect())
    }

    async fn document_rows(&self) -> Result<Vec<MapDocRow>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        // Audited: `at.grid_rows` is a literal; no values.
        let rows = match Sql::dynamic(
            sql_id!("unified_grid_and_search_index.list_document_rows"),
            format!(
                "SELECT document_uuid, source_id, conversation_name, provider, source_label, \
                    kind, created_at, account, channel \
               FROM {} \
              WHERE is_document = 1 AND document_uuid IS NOT NULL",
                at.grid_rows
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
                let provider: Option<String> = r.try_get("provider").ok().flatten();
                MapDocRow {
                    document_uuid: r.try_get("document_uuid").unwrap_or_default(),
                    source_id: r
                        .try_get::<Option<String>, _>("source_id")
                        .ok()
                        .flatten()
                        .unwrap_or_default(),
                    title: r.try_get("conversation_name").unwrap_or_default(),
                    provider: provider.unwrap_or_default(),
                    source_label: r.try_get("source_label").unwrap_or_default(),
                    kind: r.try_get("kind").unwrap_or_default(),
                    created_at: r.try_get("created_at").ok().flatten(),
                    account: r.try_get("account").unwrap_or_default(),
                    channel: r.try_get("channel").unwrap_or_default(),
                }
            })
            .collect())
    }

    async fn matching_documents(
        &self,
        q: &ParsedQuery,
    ) -> Result<std::collections::HashSet<String>, RepoError> {
        let rows = self.matching(q, KEPT_DOCUMENTS).await?;
        rows.iter()
            .map(|r| r.try_get::<String, _>("document_uuid"))
            .collect::<Result<_, _>>()
            .map_err(|e| RepoError::Internal(format!("decode document_uuid: {e}")))
    }

    async fn matching_rows(
        &self,
        q: &ParsedQuery,
    ) -> Result<Vec<(String, String, bool)>, RepoError> {
        let rows = self.matching(q, KEPT_ROWS).await?;
        rows.iter()
            .map(|r| {
                Ok((
                    r.try_get("uuid")?,
                    r.try_get("document_uuid")?,
                    r.try_get::<i64, _>("is_document")? != 0,
                ))
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(|e| RepoError::Internal(format!("decode a matching row: {e}")))
    }

    async fn documents_kept(
        &self,
        q: &ParsedQuery,
        document_uuids: &[String],
    ) -> Result<std::collections::HashSet<String>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Default::default());
        };
        let q = at.read_at(q).await?;
        let (where_sql, params) = build_where(&q);
        let wanted = serde_json::to_string(document_uuids)
            .map_err(|e| RepoError::Internal(format!("encode document ids: {e}")))?;
        let among = "document_uuid IN (SELECT value FROM json_each(?))";
        let clause = if where_sql.is_empty() {
            format!(" WHERE {among}")
        } else {
            format!("{where_sql} AND {among}")
        };
        // Audited: as `matching` — a literal table name and `build_where`'s
        // static column names; every value is bound, the ids last.
        let mut query = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.list_kept_documents"),
            format!(
                "SELECT DISTINCT document_uuid FROM {}{clause}",
                at.grid_rows
            ),
        )
        .query_as::<(String,)>();
        for p in &params {
            query = query.bind(p);
        }
        match query.bind(wanted).fetch_all(&mut *at.tx).await {
            Ok(rows) => Ok(rows.into_iter().map(|(d,)| d).collect()),
            Err(e) => Err(RepoError::Internal(e.to_string())),
        }
    }

    async fn grid_row_refs_for_documents(
        &self,
        document_uuids: &[String],
    ) -> Result<Vec<GridRowRef>, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Vec::new());
        };
        let wanted = serde_json::to_string(document_uuids)
            .map_err(|e| RepoError::Internal(format!("encode document ids: {e}")))?;
        // Audited: `at.grid_rows` is a literal; the ids are bound.
        let rows = match Sql::dynamic(
            sql_id!("unified_grid_and_search_index.list_rows_of_documents"),
            format!(
                // By uuid: an item's is time-prefixed, so a document's
                // messages come in the order they were said.
                "SELECT uuid, kind, document_uuid, provider, is_document \
             FROM {} WHERE document_uuid IN (SELECT value FROM json_each(?)) \
             ORDER BY uuid",
                at.grid_rows
            ),
        )
        .query()
        .bind(wanted)
        .fetch_all(&mut *at.tx)
        .await
        {
            Ok(rows) => rows,
            Err(e) => return Err(RepoError::Internal(e.to_string())),
        };
        Ok(rows
            .iter()
            .map(|r| GridRowRef {
                uuid: r.try_get("uuid").unwrap_or_default(),
                kind: r.try_get("kind").unwrap_or_default(),
                document_uuid: r.try_get("document_uuid").unwrap_or_default(),
                provider: r.try_get("provider").unwrap_or_default(),
                is_document: r.try_get("is_document").unwrap_or(false),
            })
            .collect())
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

    async fn people(
        &self,
        handles: &[String],
        pages: &[String],
    ) -> Result<crate::people::PeopleRows, RepoError> {
        let Some(mut at) = self.pinned().await? else {
            return Ok(Default::default());
        };
        let holding = at.person_records(PEOPLE_SQL, handles).await?;
        let numbers: Vec<Handle> = handles.iter().filter_map(|h| Handle::parse(h)).collect();
        let ends: Vec<String> = numbers
            .iter()
            .filter_map(|h| h.last_digits().map(str::to_string))
            .collect();
        let same_digits = at.person_records(SAME_DIGITS_SQL, &ends).await?;
        let pages = at.person_records(CONTACT_PAGES_SQL, pages).await?;
        let ends: std::collections::BTreeSet<String> = [&holding, &same_digits, &pages]
            .into_iter()
            .flatten()
            .flat_map(|r| &r.contact.handles)
            .filter_map(|h| h.home_digits())
            .map(|d| datalib_handle::last_digits(&d).to_string())
            .collect();
        let ends: Vec<String> = ends.into_iter().collect();
        let full_numbers = at.full_numbers(&ends).await?;
        let (weighed, authored) = at.weigh(vec![holding, same_digits, pages]).await?;
        let [holding, same_digits, pages]: [Vec<crate::people::HandleRow>; 3] = weighed
            .try_into()
            .map_err(|_| RepoError::Internal("weighed three sets of people".into()))?;
        Ok(crate::people::PeopleRows {
            holding,
            same_digits: crate::people::for_each_number(&numbers, same_digits),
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
                    m.conversation_name AS dst_title \
             FROM {} e \
             LEFT JOIN {} m INDEXED BY grid_rows_by_document \
               ON m.document_uuid = e.dst_document_uuid AND m.is_document = 1 \
             WHERE e.src_document_uuid = ? AND e.kind = ?",
                at.edges, at.grid_rows
            ),
        );
        // Audited: `at.edges` and `at.grid_rows` are literals; the uuid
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
                edge_uuid: r.try_get("edge_uuid").unwrap_or_default(),
                src_document_uuid: r.try_get("src_document_uuid").unwrap_or_default(),
                src_anchor_uuid: r
                    .try_get::<Option<String>, _>("src_anchor_uuid")
                    .unwrap_or_default(),
                dst_document_uuid: r.try_get("dst_document_uuid").unwrap_or_default(),
                dst_anchor_uuid: r
                    .try_get::<Option<String>, _>("dst_anchor_uuid")
                    .unwrap_or_default(),
                label: r.try_get::<Option<String>, _>("label").unwrap_or_default(),
                kind: r.try_get("kind").unwrap_or_default(),
            };
            out.push(EdgeRowOut {
                edge,
                dst_title: r
                    .try_get::<Option<String>, _>("dst_title")
                    .unwrap_or_default(),
            });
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
        // Audited: `at.documents` is a literal table name; the set is one
        // bound JSON array.
        let sql = Sql::dynamic(
            sql_id!("unified_grid_and_search_index.find_document_stores"),
            format!(
                "SELECT m.document_uuid, m.source_id, c.store_commit, c.store_tree FROM {} m \
             JOIN source_cursors c ON c.source_id = m.source_id \
             WHERE m.document_uuid IN (SELECT value FROM json_each(?))",
                at.documents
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
