//! Pure helpers used by `IndexRepo` implementations: dialect-agnostic
//! WHERE-builder and the [`ChatMeta`] row shape the impl returns. All SQL goes through `sqlx` against
//! [`crate::dolt_repo::DoltRepo`].

use crate::forge_reference;
use crate::group::like_pattern;
use crate::query::{Field, FilterTerm, ParsedQuery, SaidRows};
use crate::terms_keys::{self, Cells, Handed, TermsKey, TermsValue};
use datalib_query::table::{Column, SearchTable};
use datalib_schema::datalib_nodes::{DatalibNodeColumn, INDEXES as DATALIB_NODES_INDEXES};
use datalib_schema::search_terms::{SearchTermKind, FROM_THE_DOCUMENT};
use datalib_search_index::without_symbols;

/// Per-conversation header data read from `datalib_nodes`. The chat preview
/// renders the markdown body verbatim and pulls the page header from here —
/// no markdown parsing.
#[derive(Debug, Default, Clone)]
pub struct ChatMeta {
    /// The configured source's id (`datalib_nodes.source_id`); what the
    /// document view keys its per-source settings on.
    pub source_id: Option<String>,
    pub name: Option<String>,
    /// The nodes above the document, top first: its channel and
    /// workspace, its folders.
    pub above: Vec<crate::search::AboveNode>,
    pub created_at: Option<String>,
    pub source_label: Option<String>,
    /// Canonical web URL back to the provider, used for the page-level
    /// "Open in …" button.
    pub source_url: Option<String>,
    /// The picture the document is, where it is one: a
    /// `datalib:photo/…` name, which has no page on disk.
    pub image: Option<String>,
}

/// A term's value that stands for any value at all: `author:*`.
pub const ANY_VALUE: &str = "*";

/// How a set of rows a term keeps enters the `WHERE`. SQLite takes any set
/// to be 25 rows and reads the table for each, where a key's index holds
/// what a search reads: beside a key an index starts with, a set is tested
/// (`+`), and only without one does a search start from it.
fn set_of<C: Column>(q: &ParsedQuery<C>) -> &'static str {
    let starts_at_a_key = q.terms.iter().any(|t| match t.field {
        Field::Column(key) => !t.negate && t.value != ANY_VALUE && starts_an_index(key.column),
        Field::At => !t.negate,
        Field::Under(_) => !t.negate && t.value != ANY_VALUE,
        // Its table holds a row for each row of its kind alone.
        Field::OfKind(_) => !t.negate,
        Field::Before
        | Field::After
        | Field::Is(_)
        | Field::Terms(_)
        | Field::Text
        | Field::Names
        | Field::Muted => false,
    });
    if starts_at_a_key {
        "+"
    } else {
        ""
    }
}

/// Whether nothing in `q` but a time says which rows to read, so a search
/// walks them all, or all of that time, by date.
fn walks_by_date<C: Column>(q: &ParsedQuery<C>) -> bool {
    let keeps_documents = <C::Table as SearchTable>::FLAGS
        .iter()
        .any(|(_, column)| q.flag(*column) == Some(true));
    !keeps_documents
        && q.terms
            .iter()
            .all(|t| t.negate || matches!(t.field, Field::Before | Field::After | Field::Is(_)))
}

fn starts_an_index<C: Column>(column: C) -> bool {
    DATALIB_NODES_INDEXES.iter().any(|(table, ddl)| {
        *table == <C::Table as SearchTable>::TABLE && first_column(ddl) == Some(column.as_str())
    })
}

/// The column an index's `CREATE INDEX` statement starts with.
fn first_column(ddl: &str) -> Option<&str> {
    ddl.rsplit('(')
        .next()
        .and_then(|columns| columns.split([',', ')']).next())
}

/// The name of the index of `datalib_nodes` that starts with `column`.
pub fn index_starting_with(column: DatalibNodeColumn) -> Option<&'static str> {
    DATALIB_NODES_INDEXES
        .iter()
        .find(|(table, ddl)| {
            *table == "datalib_nodes" && first_column(ddl) == Some(column.as_str())
        })
        .and_then(|(_, ddl)| ddl.strip_prefix("CREATE INDEX IF NOT EXISTS "))
        .and_then(|rest| rest.split_whitespace().next())
}

/// Which of a node's facts a term tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Facts {
    /// The node's own, which is what a listing shows.
    Own,
    /// Its own and what its document hands it
    /// (`docs/dev/search.md` §"What a node is handed").
    OwnAndHanded,
}

/// Build the SQL `WHERE` clause (with a leading space) and the matching
/// parameter list for a parsed query's terms, and for its free text when
/// the table matches free text with `LIKE`; a ranked table's free text is
/// the search index's.
pub fn build_where<C: Column>(q: &ParsedQuery<C>) -> (String, Vec<String>) {
    where_by(q, Facts::Own)
}

fn where_by<C: Column>(q: &ParsedQuery<C>, facts: Facts) -> (String, Vec<String>) {
    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<String> = Vec::new();

    for (_, column) in <C::Table as SearchTable>::FLAGS {
        if let Some(on) = q.flag(*column) {
            clauses.push(format!("{} = {}", column.as_str(), i32::from(on)));
        }
    }

    // Per-term AND filters. Each occurrence is its own clause —
    // repeating the same field with different values produces an empty
    // result, which matches the "keep only X then keep only Y"
    // tree-zoom UX.
    let pk = <C::Table as SearchTable>::PRIMARY_KEY.as_str();
    let set = set_of(q);
    let by_date = walks_by_date(q);
    // Where a track answers, what asks for a place or a time is one clause
    // with an arm for the tracks, and otherwise each term is its own.
    let tracks = q
        .tracks
        .answering(asked_places(q).map(|t| t.value.as_str()));
    let mut there: (Vec<String>, Vec<String>) = Default::default();
    for term in &q.terms {
        let (clause, bound) = match term.field {
            Field::Terms(key) => terms_clause(set, key, term, facts),
            Field::Names => names_clause(set, term),
            Field::Text => text_clause(set, term),
            Field::At => crate::at_node::clause(&term.value, term.arms, term.negate),
            Field::Under(under) if by_date && term.negate => {
                crate::under_node::left_out_of_a_walk(under, &term.values())
            }
            Field::Under(under) => crate::under_node::clause(under, &term.values(), term.negate),
            Field::OfKind(column) => {
                crate::kind_columns::clause(column, &term.values(), term.negate)
            }
            Field::Muted => crate::query::muted_clause(pk, term),
            Field::Before | Field::After | Field::Is(_) | Field::Column(_) => {
                (String::new(), Vec::new())
            }
        };
        if !clause.is_empty() {
            let excluded = q.tracks.there(&term.value);
            if !tracks.is_empty() && is_asked_place(term) {
                there.0.push(clause);
                there.1.extend(bound);
            } else if names_a_place(term) && term.negate && !excluded.is_empty() {
                clauses.push(format!("{clause} AND NOT {}", among_rows("datalib_nodes")));
                params.extend(bound);
                params.push(json_array(&excluded));
            } else {
                clauses.push(clause);
                params.extend(bound);
            }
            continue;
        }
        // Before/after are a range, below; `is:` is a flag, above.
        let Field::Column(key) = term.field else {
            continue;
        };
        let col = key.column.as_str();
        // `author:*` is the rows with an author, `-author:*` the rows with
        // none; an empty value is none, as the grid shows it.
        if term.value == ANY_VALUE {
            clauses.push(if term.negate {
                format!("({col} IS NULL OR {col} = '')")
            } else {
                format!("({col} IS NOT NULL AND {col} != '')")
            });
            continue;
        }
        // A uuid is stored one way (`grid_index::uuids_one_way`), so it is
        // typed that way too.
        let uuid = datalib_uuid_text::canonical(&term.value);
        // `upstream_id` is as the source wrote it, which a uuid's term is
        // not. Datalib's own id for a row is a uuid too, and `id:` takes
        // either.
        if let (Some(uuid), true) = (&uuid, col == DatalibNodeColumn::UpstreamId.as_str()) {
            let not = if term.negate { "NOT " } else { "" };
            clauses.push(format!(
                "rowid {not}IN (SELECT t.row_id FROM terms t WHERE t.kind = {} \
                 AND t.val_id IN (SELECT val_id FROM vals WHERE value = ?) \
                 UNION SELECT row_id FROM rows WHERE uuid = ?)",
                SearchTermKind::UpstreamId.code()
            ));
            params.extend([uuid.clone(), uuid.clone()]);
            continue;
        }
        let value = uuid.unwrap_or_else(|| term.value.clone());
        // `id:` also takes the id an email's sender stamped on it, and
        // what people call a pull request.
        if col == DatalibNodeColumn::UpstreamId.as_str() {
            let by_another_id = format!(
                "rowid IN (SELECT t.row_id FROM terms t WHERE t.kind IN ({}, {}) \
                 AND t.val_id IN (SELECT val_id FROM vals WHERE value = ?))",
                SearchTermKind::MessageId.code(),
                SearchTermKind::Reference.code()
            );
            clauses.push(if term.negate {
                format!("(({col} IS NULL OR {col} != ?) AND NOT {by_another_id})")
            } else {
                format!("({col} = ? OR {by_another_id})")
            });
            params.extend([value.clone(), value]);
            continue;
        }
        let values = term.held.clone().unwrap_or_else(|| vec![value]);
        if term.negate {
            // Nullable columns: NULL would pass `col != ?` as unknown
            // and be dropped, which surprises users who didn't ask to
            // exclude unset values. Explicitly keep nulls.
            let (is_not, bound) = match values.as_slice() {
                [one] => (format!("{col} != ?"), vec![one.clone()]),
                _ => (
                    format!("{col} NOT IN (SELECT value FROM json_each(?))"),
                    vec![json_array(&values)],
                ),
            };
            clauses.push(format!("({col} IS NULL OR {is_not})"));
            params.extend(bound);
        } else {
            let (is, bound) = is_one_of(col, &values);
            clauses.push(is);
            params.extend(bound);
        }
    }

    // The range column is a UTC stamp, the one the grid sorts on, so
    // before:/after: bounds agree with display order across rows recorded
    // in different local offsets. The user-typed bound is normalized to
    // UTC first (datalib_time): a naive value means local machine time.
    // `after:` holds its own instant, so a day holds what is at its midnight.
    // `ParsedQuery` has refused a bound that is no time.
    if let Some(range) = <C::Table as SearchTable>::RANGE {
        let (clause, bound) = time_clause(set, range.as_str(), &q.terms, facts);
        if !clause.is_empty() {
            let to = match tracks.is_empty() {
                true => (&mut clauses, &mut params),
                false => (&mut there.0, &mut there.1),
            };
            to.0.push(clause);
            to.1.extend(bound);
        }
    }
    if !tracks.is_empty() {
        let nodes = there.0.join(" AND ");
        clauses.push(format!("(({nodes}) OR {})", among_rows("datalib_nodes")));
        params.extend(there.1);
        params.push(json_array(&tracks));
    }

    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    (where_sql, params)
}

fn names_a_place<C>(term: &FilterTerm<C>) -> bool {
    matches!(term.field, Field::Terms(key) if key.cells != Cells::AsTerm)
}

fn is_asked_place<C>(term: &FilterTerm<C>) -> bool {
    names_a_place(term) && !term.negate
}

fn asked_places<C: Column>(q: &ParsedQuery<C>) -> impl Iterator<Item = &FilterTerm<C>> {
    q.terms.iter().filter(|t| is_asked_place(t))
}

/// `column` is one of `values`, and what it binds: `= ?` for one, else
/// `IN` over one bound JSON array.
pub(crate) fn is_one_of(column: &str, values: &[String]) -> (String, Vec<String>) {
    match values {
        [one] => (format!("{column} = ?"), vec![one.clone()]),
        _ => (
            format!("{column} IN (SELECT value FROM json_each(?))"),
            vec![json_array(values)],
        ),
    }
}

/// `values` as the one JSON array a `json_each(?)` reads.
pub(crate) fn json_array(values: &[String]) -> String {
    serde_json::to_string(values).expect("a list of strings is JSON")
}

/// `before:` and `after:` as one clause over the stamp `col`, and what it
/// binds; empty with neither. Where `set` is `+` (as [`set_of`] says), no
/// index is looked up for the nodes with no time, so the search starts from
/// its key and not from a year of nodes.
fn time_clause<C>(
    set: &str,
    col: &str,
    terms: &[FilterTerm<C>],
    facts: Facts,
) -> (String, Vec<String>) {
    let bounds = |negated: bool| -> Vec<(&'static str, String)> {
        terms
            .iter()
            .filter(|t| t.negate == negated)
            .filter_map(|t| {
                let op = match t.field {
                    Field::Before => "<",
                    Field::After => ">=",
                    _ => return None,
                };
                Some((op, datalib_time::normalize_user_time_to_utc(&t.value)?))
            })
            .collect()
    };
    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<String> = Vec::new();
    let kept = bounds(false);
    if !kept.is_empty() {
        let within = |col: &str| {
            let each: Vec<String> = kept.iter().map(|(op, _)| format!("{col} {op} ?")).collect();
            each.join(" AND ")
        };
        let values = || kept.iter().map(|(_, at)| at.clone());
        params.extend(values());
        clauses.push(match facts {
            Facts::Own => within(col),
            Facts::OwnAndHanded => {
                params.extend(values());
                let handed = its_document_is(&within("d.touched_at_utc"));
                format!("(({}) OR ({set}{col} IS NULL AND {handed}))", within(col))
            }
        });
    }
    for (op, at) in bounds(true) {
        let outside = if op == "<" { ">=" } else { "<" };
        params.push(at.clone());
        clauses.push(match facts {
            Facts::Own => format!("({col} IS NULL OR {col} {outside} ?)"),
            Facts::OwnAndHanded => {
                params.push(at);
                let handed = its_document_is(&format!("d.touched_at_utc {op} ?"));
                format!("({col} {outside} ? OR ({set}{col} IS NULL AND NOT {handed}))")
            }
        });
    }
    (clauses.join(" AND "), params)
}

/// Whether the row of `datalib_nodes` in hand is in a document, `d`, that
/// `test` holds of.
fn its_document_is(test: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM rows i JOIN datalib_nodes d ON d.rowid = i.doc_row_id \
         WHERE i.row_id = datalib_nodes.rowid AND i.row_id != i.doc_row_id AND {test})"
    )
}

/// The index a narrowing to documents reads alone, which holds each
/// document's id and source beside the flag. Fetching those from the
/// table instead took seconds a search on a cold disk: one random read
/// for each of a library's documents.
pub const DOCUMENTS_INDEX: &str = "nodes_by_is_document";

/// What [`matching_sql`] reads of each document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Matched {
    /// Its uuid.
    Documents,
    /// Its uuid, the rows kept of it, by what each says and is handed
    /// ([`Facts::OwnAndHanded`]), which of those only its title says the
    /// words for ([`by_title_alone`]), and whether its own row is one. The
    /// rows come as one, since a date range keeps a million of them and the
    /// driver hands rows over one at a time.
    Rows,
}

/// `read` of every document `q`'s terms keep a row of, and
/// the values to bind: what a search narrows by before it ranks. The
/// filter comes out of `datalib_nodes`' indexes as row ids, which every one
/// of them ends in, and the row and its document are read from `rows`
/// by those integers, never from the table. Names [`DOCUMENTS_INDEX`]
/// when the terms are `is:document` and `source:` alone, so the plan
/// cannot drift back to the table.
pub fn matching_sql(
    datalib_nodes: &str,
    read: Matched,
    q: &ParsedQuery<DatalibNodeColumn>,
) -> (String, Vec<String>) {
    let (where_sql, filter_params) = match read {
        Matched::Documents => build_where(q),
        Matched::Rows => where_by(q, Facts::OwnAndHanded),
    };
    let (columns, mut params) = match read {
        Matched::Documents => ("d.uuid AS document_uuid".to_string(), Vec::new()),
        Matched::Rows => {
            let (by_title, bound) = match by_title_alone(q) {
                None => ("'[]'".to_string(), Vec::new()),
                Some((alone, bound)) => (
                    format!("json_group_array(r.uuid) FILTER (WHERE {alone})"),
                    bound,
                ),
            };
            (
                format!(
                    "d.uuid AS document_uuid, json_group_array(r.uuid) AS uuids, \
                     {by_title} AS by_title, max(r.is_document) AS own_row"
                ),
                bound,
            )
        }
    };
    params.extend(filter_params);
    let indexed = if documents_and_sources_only(q) {
        format!(" INDEXED BY {DOCUMENTS_INDEX}")
    } else {
        String::new()
    };
    let kept = if where_sql.is_empty() {
        String::new()
    } else {
        format!(" WHERE r.row_id IN (SELECT rowid FROM {datalib_nodes}{indexed}{where_sql})")
    };
    (
        format!(
            "SELECT {columns} FROM rows r JOIN rows d ON d.row_id = r.doc_row_id{kept} \
             GROUP BY r.doc_row_id"
        ),
        params,
    )
}

/// The index every count by cell walks.
pub const CELLS_INDEX: &str = "nodes_by_h3";

/// How many located rows `q`'s structured terms keep in each cell at the
/// resolution `bits` round to, and the values to bind. A row's cell is
/// its stored finest cell with the bits applied, so nothing is stored per
/// resolution. With `ranges`, only rows inside them are read, one walk of
/// [`CELLS_INDEX`] per range, the ranges bound as one JSON array of
/// `[first, last]` pairs so a tile may need any number of them; with
/// `among`, only the rows whose uuids the one bound JSON array names.
pub fn cell_counts_sql(
    datalib_nodes: &str,
    q: &ParsedQuery<DatalibNodeColumn>,
    bits: datalib_h3::ParentBits,
    ranges: Option<&[std::ops::RangeInclusive<i64>]>,
    among: Option<&str>,
) -> (String, Vec<String>) {
    let (where_sql, filter_params) = build_where(q);
    let filter = where_sql
        .strip_prefix(" WHERE ")
        .map(|clauses| format!(" AND {clauses}"))
        .unwrap_or_default();
    let col = DatalibNodeColumn::H3.as_str();
    let mut params = Vec::new();
    // The spans get column names of their own: `json_each`'s `key`,
    // `value` and `path` would be ambiguous beside the filter's columns.
    let (spans, from, located) = match ranges {
        None => (String::new(), String::new(), format!("{col} IS NOT NULL")),
        Some(ranges) => {
            params.push(spans(ranges));
            (
                "WITH cell_spans(span_first, span_last) AS (\
                 SELECT json_extract(value, '$[0]'), json_extract(value, '$[1]') \
                 FROM json_each(?)) "
                    .to_string(),
                "cell_spans CROSS JOIN ".to_string(),
                format!("{col} BETWEEN span_first AND span_last"),
            )
        }
    };
    let mut sql = format!(
        "{spans}SELECT ({col} & {keep}) | {set} AS cell, COUNT(*) AS n \
         FROM {from}{datalib_nodes} INDEXED BY {CELLS_INDEX} WHERE {located}",
        keep = bits.keep,
        set = bits.set,
    );
    if let Some(uuids) = among {
        sql.push_str(&format!(" AND {}", among_rows(datalib_nodes)));
        params.push(uuids.to_string());
    }
    sql.push_str(&filter);
    params.extend(filter_params);
    sql.push_str(" GROUP BY cell");
    (sql, params)
}

/// The clause keeping the rows whose uuids one bound JSON array lists. By
/// row id, so they are read in the table's order: a common word finds a
/// hundred thousand, and read in their uuids' order, to sort by date, they
/// took 13 s from a cold disk, not 3.
pub fn among_rows(datalib_nodes: &str) -> String {
    format!(
        "rowid IN (SELECT rowid FROM {datalib_nodes} \
         WHERE uuid IN (SELECT value FROM json_each(?)))"
    )
}

fn documents_and_sources_only(q: &ParsedQuery<DatalibNodeColumn>) -> bool {
    q.documents() == Some(true)
        && q.terms.iter().all(|t| match t.field {
            Field::Is(column) => column == DatalibNodeColumn::IsDocument,
            Field::Column(key) => key.column == DatalibNodeColumn::SourceId,
            Field::Before
            | Field::After
            | Field::Terms(_)
            | Field::Text
            | Field::Names
            | Field::At
            | Field::Under(_)
            | Field::OfKind(_)
            | Field::Muted => false,
        })
}

/// One word as typed, as FTS5 finds it: itself, or any spelling of the
/// pull request it names ([`forge_reference`]).
pub fn fts5_word(word: &str) -> String {
    let Some(named) = forge_reference::parse(word) else {
        return phrase(word);
    };
    let spellings: Vec<String> = named.phrases().iter().map(|p| phrase(p)).collect();
    match spellings.as_slice() {
        [one] => one.clone(),
        any => format!("({})", any.join(" OR ")),
    }
}

/// `text` as an FTS5 phrase: its words in order, each whole.
pub fn phrase(text: &str) -> String {
    format!("\"{}\"", without_symbols(text).replace('"', "\"\""))
}

/// `term`'s words in order as an FTS5 query: a pull request unquoted, in
/// any spelling.
fn words_of<C>(term: &FilterTerm<C>) -> String {
    if term.quoted {
        phrase(&term.value)
    } else {
        fts5_word(&term.value)
    }
}

/// The row ids of the rows that say a text term's words themselves: a row a
/// message is when its message holds them, a document's own row (whose uuid
/// is its document's) when its title or any piece of it does. A row the
/// search index does not hold holds no words.
const SAYS_IT: &str = "SELECT said.row_id FROM search_fts f \
     JOIN search_nodes n ON n.node_id = f.rowid \
     JOIN rows said ON said.uuid = n.uuid WHERE search_fts MATCH ? \
     UNION SELECT said.row_id FROM search_fts f \
     JOIN search_nodes n ON n.node_id = f.rowid \
     JOIN search_documents d ON d.doc_id = n.doc_id \
     JOIN rows said ON said.uuid = d.document_uuid WHERE search_fts MATCH ?";

/// The row ids of the documents whose title holds a text term's words.
const TITLED: &str = "SELECT titled.row_id FROM search_fts f \
     JOIN search_nodes n ON n.node_id = f.rowid \
     JOIN search_documents d ON d.doc_id = n.doc_id \
     JOIN rows titled ON titled.uuid = d.document_uuid WHERE search_fts MATCH ?";

fn says_it(words: &str) -> [String; 2] {
    [
        format!("{{body}} : ({words})"),
        format!("{{title body}} : ({words})"),
    ]
}

fn titled(words: &str) -> String {
    format!("{{title}} : ({words})")
}

/// The rows that say `term`'s words, or that are in a document whose title
/// does: an email answers for its thread's subject. With `-`, every other
/// row. What a search keeps of a document is narrower
/// ([`by_title_alone`]).
fn text_clause<C>(set: &str, term: &FilterTerm<C>) -> (String, Vec<String>) {
    let words = words_of(term);
    let mut bound = says_it(&words).to_vec();
    bound.push(titled(&words));
    let not = if term.negate { "NOT " } else { "" };
    (
        format!(
            "{set}rowid {not}IN ({SAYS_IT} UNION SELECT inside.row_id FROM rows inside \
             WHERE inside.doc_row_id IN ({TITLED}))"
        ),
        bound,
    )
}

/// Of the rows `r` that [`build_where`] keeps, those kept for their
/// document's title where they do not say the words themselves, as one
/// condition and the values to bind; `None` with no words asked for.
/// The title is looked at first: few documents have it, and where none
/// does SQLite never works out who says the words.
fn by_title_alone<C: Column>(q: &ParsedQuery<C>) -> Option<(String, Vec<String>)> {
    let (clauses, bound): (Vec<String>, Vec<Vec<String>>) = q
        .terms
        .iter()
        .filter(|t| t.field == Field::Text && !t.negate)
        .map(|t| {
            let words = words_of(t);
            let [body, anywhere] = says_it(&words);
            (
                format!("(r.doc_row_id IN ({TITLED}) AND r.row_id NOT IN ({SAYS_IT}))"),
                vec![titled(&words), body, anywhere],
            )
        })
        .unzip();
    (!clauses.is_empty()).then(|| (clauses.join(" OR "), bound.concat()))
}

/// The rows that name `term`'s id or handle, whole and case-blind, in any
/// of their terms or, as one of [`FROM_THE_DOCUMENT`], in their
/// document's; and for a uuid, the row it is and every row of the document
/// it is, read off `rows`' own indexes; or with `-`, none of these.
/// Both spellings are asked for, as a person key asks: the handle, and the
/// address as typed, which an author with no handle is filed under. A
/// number is asked for without its country code too, as a card may have it.
fn names_clause<C>(set: &str, term: &FilterTerm<C>) -> (String, Vec<String>) {
    let not = if term.negate { "NOT " } else { "" };
    let mut values = vec![term.value.clone()];
    if let Some(id) = crate::query::identifier(&term.value).filter(|id| *id != term.value) {
        values.extend(terms_keys::spelled_at_home(&id));
        values.push(id);
    }
    let any = vec!["value = ? COLLATE NOCASE"; values.len()].join(" OR ");
    // A `Message-ID` is found by `id:` alone.
    let named = format!(
        "t.kind != {} AND t.val_id IN (SELECT val_id FROM vals WHERE {any})",
        SearchTermKind::MessageId.code()
    );
    let mut bound: Vec<String> = values.iter().chain(&values).cloned().collect();
    let by_uuid = match datalib_uuid_text::at_end(&term.value) {
        Some(uuid) => {
            bound.extend([uuid.clone(), uuid]);
            " UNION SELECT row_id FROM rows WHERE uuid = ? \
             UNION SELECT r.row_id FROM rows d JOIN rows r ON r.doc_row_id = d.row_id \
             WHERE d.uuid = ?"
        }
        None => "",
    };
    (
        format!(
            "{set}rowid {not}IN (SELECT t.row_id FROM terms t WHERE {named} \
             UNION SELECT r.row_id FROM terms t JOIN rows r ON r.doc_row_id = t.row_id \
             WHERE t.kind IN ({}) AND {named}{by_uuid})",
            codes(FROM_THE_DOCUMENT)
        ),
        bound,
    )
}

/// `kinds` as their codes, a list SQL reads. They are the enum's own
/// numbers, so they are written in.
fn codes(kinds: &[SearchTermKind]) -> String {
    kinds
        .iter()
        .map(|k| k.code().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The rows whose search terms of `key`'s kinds hold `value`, or that
/// what a person said matching it is about ([`FilterTerm::said`]), as one
/// clause and the values it binds. The kinds are the enum's own codes, so
/// they are written in; the value is bound.
fn terms_clause<C>(
    set: &str,
    key: &TermsKey,
    term: &FilterTerm<C>,
    facts: Facts,
) -> (String, Vec<String>) {
    if let Some(clause) = cell_clause(set, key, term) {
        return clause;
    }
    let said = term.said.as_ref().map(|rows| said_clause(set, rows));
    let kinds = key.kinds();
    let indexed = (!kinds.is_empty()).then(|| indexed_terms_clause(set, key, term, facts));
    let not = if term.negate { "NOT " } else { "" };
    match (indexed, said) {
        (Some(indexed), None) => indexed,
        (indexed, said) => {
            let mut arms: Vec<String> = Vec::new();
            let mut bound: Vec<String> = Vec::new();
            for (clause, values) in [indexed.map(|(c, v)| (unnegated(c), v)), said]
                .into_iter()
                .flatten()
                .filter(|(c, _)| !c.is_empty())
            {
                arms.push(clause);
                bound.extend(values);
            }
            let any = match arms.as_slice() {
                [] => "0".to_string(),
                [one] => one.clone(),
                _ => format!("({})", arms.join(" OR ")),
            };
            (format!("{not}{any}"), bound)
        }
    }
}

/// An indexed terms clause as the rows it keeps, whatever its term's `-`.
fn unnegated(clause: String) -> String {
    clause.replacen("rowid NOT IN ", "rowid IN ", 1)
}

/// The rows what a person said is about: a node itself, the rows of a
/// node that is a document, what is directly in or filed under a node
/// that is a place, and every row with one of a person's handles in any
/// part; each arm only where it has
/// anything, so a search asks only of the indexes it needs.
fn said_clause(set: &str, rows: &SaidRows) -> (String, Vec<String>) {
    let json = |v: &[String]| serde_json::Value::from(v.to_vec()).to_string();
    let mut arms: Vec<String> = Vec::new();
    let mut bound: Vec<String> = Vec::new();
    if !rows.nodes.is_empty() {
        arms.push(
            "(uuid IN (SELECT value FROM json_each(?)) \
              OR document_uuid IN (SELECT value FROM json_each(?)) \
              OR place_uuid IN (SELECT value FROM json_each(?)) \
              OR document_uuid IN \
             (SELECT node_uuid FROM node_filings INDEXED BY node_filings_by_under \
              WHERE under_uuid IN (SELECT value FROM json_each(?))))"
                .to_string(),
        );
        bound.extend(std::iter::repeat_n(json(&rows.nodes), 4));
    }
    if !rows.handles.is_empty() {
        let people: Vec<SearchTermKind> = terms_keys::WITH.kinds();
        arms.push(format!(
            "{set}rowid IN (SELECT t.row_id FROM terms t WHERE t.kind IN ({}) \
             AND t.val_id IN (SELECT val_id FROM vals \
                              WHERE value IN (SELECT value FROM json_each(?))))",
            codes(&people)
        ));
        bound.push(json(&rows.handles));
    }
    let clause = match arms.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        _ => format!("({})", arms.join(" OR ")),
    };
    (clause, bound)
}

/// The rows whose search terms of `key`'s kinds hold `value`, and with
/// [`Facts::OwnAndHanded`] those their document hands one.
fn indexed_terms_clause<C>(
    set: &str,
    key: &TermsKey,
    term: &FilterTerm<C>,
    facts: Facts,
) -> (String, Vec<String>) {
    let (matched, bound) = match terms_keys::value_of(key, &term.value, term.quoted, ANY_VALUE) {
        TermsValue::Any => (String::new(), Vec::new()),
        // `vals_nocase` and `names_by_name` serve each `=`: a whole value,
        // case-blind.
        TermsValue::Exact { values, by_name } => {
            let mut any: Vec<String> = values
                .iter()
                .map(|_| "value = ? COLLATE NOCASE".to_string())
                .collect();
            let mut bound = values;
            // `rating:>9` names no value, so matches no row.
            if any.is_empty() && by_name.is_none() {
                any.push("0".to_string());
            }
            if let Some(name) = by_name {
                any.push(
                    "value IN (SELECT handle FROM names WHERE name = ? COLLATE NOCASE)".to_string(),
                );
                bound.push(name);
            }
            (
                format!(
                    " AND t.val_id IN (SELECT val_id FROM vals WHERE {})",
                    any.join(" OR ")
                ),
                bound,
            )
        }
        // `vals_fts` tokenizes the value as the terms were, so the phrase
        // is the words in order, each whole.
        TermsValue::Words {
            text,
            by_name,
            digits,
        } => {
            let phrase = format!("\"{}\"", text.replace('"', "\"\""));
            let names = if by_name {
                " OR t.val_id IN (SELECT val_id FROM vals WHERE value IN \
                     (SELECT handle FROM names WHERE name = ? COLLATE NOCASE))"
                    .to_string()
            } else {
                String::new()
            };
            let mut bound = vec![phrase];
            bound.extend(by_name.then_some(text));
            let number = or_ending_in(digits.as_deref(), &mut bound);
            (
                format!(
                    " AND (t.val_id IN (SELECT rowid FROM vals_fts \
                     WHERE vals_fts MATCH ?){names}{number})"
                ),
                bound,
            )
        }
        TermsValue::Partial {
            text,
            by_name,
            digits,
        } => {
            let (held, needle) = vals_holding("t.val_id", &text);
            let names = if by_name {
                " OR t.val_id IN (SELECT val_id FROM vals WHERE value IN \
                     (SELECT handle FROM names WHERE LOWER(name) LIKE ? ESCAPE '\\'))"
                    .to_string()
            } else {
                String::new()
            };
            let mut bound = vec![needle];
            bound.extend(by_name.then(|| like_pattern(&text)));
            let number = or_ending_in(digits.as_deref(), &mut bound);
            (format!(" AND ({held}{names}{number})"), bound)
        }
        // A contact, or the owner, is its handles, read before the query
        // runs; none read is no row (an empty array), and the applet refuses
        // one it could not read before it gets here.
        TermsValue::Contact(_) | TermsValue::Me => {
            let handles = term.handles.as_deref().unwrap_or_default();
            (
                " AND t.val_id IN (SELECT val_id FROM vals \
                     WHERE value IN (SELECT value FROM json_each(?)))"
                    .to_string(),
                vec![serde_json::Value::from(handles.to_vec()).to_string()],
            )
        }
    };
    let not = if term.negate { "NOT " } else { "" };
    let kinds = codes(&key.kinds());
    let own = format!("SELECT t.row_id FROM terms t WHERE t.kind IN ({kinds}){matched}");
    let unsaid = match (facts, key.handed) {
        (Facts::Own, _) | (_, Handed::Never) => {
            return (format!("{set}rowid {not}IN ({own})"), bound)
        }
        (Facts::OwnAndHanded, Handed::Always) => String::new(),
        (Facts::OwnAndHanded, Handed::WhereUnsaid) => format!(
            " WHERE NOT EXISTS (SELECT 1 FROM terms s \
               WHERE s.row_id = i.row_id AND s.kind IN ({kinds}))"
        ),
    };
    (
        format!(
            "{set}rowid {not}IN (WITH own AS ({own}) SELECT row_id FROM own UNION ALL \
             SELECT i.row_id FROM own JOIN rows i ON i.doc_row_id = own.row_id{unsaid})"
        ),
        bound,
    )
}

/// The values ending in a phone number's `digits`, as one more arm of a
/// clause, and what it binds. Digits alone, so nothing in them is a
/// wildcard.
fn or_ending_in(digits: Option<&str>, bound: &mut Vec<String>) -> String {
    let Some(digits) = digits else {
        return String::new();
    };
    let (held, needle) = vals_holding("v.val_id", digits);
    bound.extend([needle, format!("%{digits}")]);
    format!(
        " OR t.val_id IN (SELECT v.val_id FROM vals v \
             WHERE {held} AND v.value LIKE ?)"
    )
}

/// The values in `vals` holding `typed`, case-blind, as a clause over
/// `val_id` and the one value it binds. `vals_tri` looks up a run of
/// three characters or more; anything shorter reads every value.
pub(crate) fn vals_holding(val_id: &str, typed: &str) -> (String, String) {
    if typed.chars().count() >= 3 {
        (
            format!("{val_id} IN (SELECT rowid FROM vals_tri WHERE vals_tri MATCH ?)"),
            format!("\"{}\"", typed.replace('"', "\"\"")),
        )
    } else {
        (
            format!("{val_id} IN (SELECT val_id FROM vals WHERE LOWER(value) LIKE ? ESCAPE '\\')"),
            like_pattern(typed),
        )
    }
}

/// A value on a key that reads the location column (`h3:`, `near:`,
/// `bbox:`): the rows whose location is in its ranges
/// (datalib/backend/h3/README.md), as a set of row ids. A `bbox:` or a
/// `near:` is hundreds of ranges, and written as one `OR` each SQLite
/// adds up a price for them that a walk of every row by date beats.
fn cell_clause<C>(
    set: &str,
    key: &TermsKey,
    term: &FilterTerm<C>,
) -> Option<(String, Vec<String>)> {
    let ranges = match key.cells {
        Cells::AsTerm => return None,
        Cells::Inside => vec![datalib_h3::finest_range(datalib_h3::parse(&term.value)?)],
        Cells::Circle => datalib_h3::circle_ranges(&datalib_h3::parse_circle(&term.value)?),
        Cells::Box => datalib_h3::box_ranges(&datalib_h3::parse_box(&term.value)?),
    };
    let not = if term.negate { "NOT " } else { "" };
    Some((
        format!(
            "{set}rowid {not}IN (SELECT located.rowid FROM json_each(?) span \
             CROSS JOIN datalib_nodes located INDEXED BY {CELLS_INDEX} \
             WHERE located.{} BETWEEN json_extract(span.value, '$[0]') \
             AND json_extract(span.value, '$[1]'))",
            DatalibNodeColumn::H3.as_str()
        ),
        vec![spans(&ranges)],
    ))
}

/// Ranges of cells as the JSON array a statement joins to.
pub(crate) fn spans(ranges: &[std::ops::RangeInclusive<i64>]) -> String {
    let pairs: Vec<[i64; 2]> = ranges.iter().map(|r| [*r.start(), *r.end()]).collect();
    serde_json::to_string(&pairs).expect("integers encode")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::parse_query;

    /// A table the tests declare, with no range and no flags.
    mod log {
        #[allow(dead_code)]
        #[derive(datalib_etl_macros::PortableTable)]
        #[portable_table(table = "log", primary_key = "seq", search(order = "seq desc"))]
        pub struct Entry {
            #[col(sql = "INTEGER")]
            pub seq: i64,
            #[col(sql = "TEXT", search = "who", alias = "officer")]
            pub author: Option<String>,
            #[col(sql = "TEXT")]
            pub body: String,
        }
    }
    use log::EntryColumn;

    #[test]
    fn a_key_is_read_under_its_other_name_too() {
        let q = ParsedQuery::<EntryColumn>::parse("officer:worf");
        assert_eq!(q.refusal(), None);
        let (sql, params) = build_where(&q);
        assert_eq!(sql, " WHERE author = ?");
        assert_eq!(params, ["worf"]);
        assert_eq!(crate::sort::default_order::<log::Entry>(), "seq DESC");
    }

    /// What a table does not have is refused by name: a range, a flag, a
    /// column it gives another key.
    #[test]
    fn a_table_refuses_the_keys_it_lacks() {
        for q in ["before:2025-01-01", "is:document", "author:worf"] {
            let why = ParsedQuery::<EntryColumn>::parse(q).refusal();
            let key = q.split(':').next().unwrap();
            assert!(
                why.as_deref()
                    .is_some_and(|w| w.contains(&format!("`{key}:`"))),
                "{q}: {why:?}"
            );
        }
    }

    /// `before:` and `after:` compare the UTC twin of `touched_at`, the
    /// column the grid sorts by, with the bound normalized to UTC, and
    /// `after:` holds its own instant.
    #[test]
    fn before_and_after_bound_the_utc_stamp() {
        let (sql, params) = build_where(&parse_query(
            "after:2025-01-01T00:00:00Z before:2025-02-01T00:00:00Z",
        ));
        assert_eq!(sql, " WHERE touched_at_utc >= ? AND touched_at_utc < ?");
        assert_eq!(params.len(), 2);
        assert!(params[0].starts_with("2025-01-01"), "{params:?}");
        assert!(params[1].starts_with("2025-02-01"), "{params:?}");
    }

    /// The first bound of each key was read and the rest dropped, so two
    /// windows answered for the first one alone, and `-after:` for all time.
    #[test]
    fn every_bound_counts_the_second_and_the_negated_ones_too() {
        let (sql, params) = build_where(&parse_query(
            "after:2025-01-01T00:00:00Z after:2025-02-01T00:00:00Z -before:2025-03-01T00:00:00Z",
        ));
        assert_eq!(
            sql,
            " WHERE touched_at_utc >= ? AND touched_at_utc >= ? \
             AND (touched_at_utc IS NULL OR touched_at_utc >= ?)"
        );
        assert_eq!(params.len(), 3);
        let (sql, _) = build_where(&parse_query("-after:2025-01-01T00:00:00Z"));
        assert_eq!(sql, " WHERE (touched_at_utc IS NULL OR touched_at_utc < ?)");
    }

    #[test]
    fn empty_query_produces_no_where() {
        let (sql, params) = build_where(&parse_query(""));
        assert!(sql.is_empty());
        assert!(params.is_empty());
    }

    #[test]
    fn is_document_is_a_column_test_not_a_kind_list() {
        let (sql, params) = build_where(&parse_query("is:document"));
        assert_eq!(sql, " WHERE is_document = 1");
        assert!(params.is_empty());
        let (sql, _) = build_where(&parse_query("-is:document"));
        assert_eq!(sql, " WHERE is_document = 0");
    }

    /// `author:*` keeps the rows with an author and `-author:*` the rows
    /// with none, an empty one included; nothing is bound.
    #[test]
    fn a_star_is_any_value_and_its_negation_none() {
        let (sql, params) = build_where(&parse_query("kind:* -diff_changed_columns:*"));
        assert_eq!(
            sql,
            " WHERE (kind IS NOT NULL AND kind != '') AND (diff_changed_columns IS NULL OR diff_changed_columns = '')"
        );
        assert!(params.is_empty(), "{params:?}");
    }

    /// A row's `source_id` is set once when the row is written; the filter
    /// only compares, so the `(source_id, …)` index can serve it.
    #[test]
    fn source_id_filter_is_equality_on_the_column() {
        let (sql, params) = build_where(&parse_query("source:slack_work"));
        assert_eq!(sql, " WHERE source_id = ?");
        assert_eq!(params, vec!["slack_work"]);

        let (sql, params) = build_where(&parse_query("-source:slack_work"));
        assert_eq!(sql, " WHERE (source_id IS NULL OR source_id != ?)");
        assert_eq!(params, vec!["slack_work"]);
    }

    /// A person key reads the attached search terms: a handle by its one
    /// value, a quoted name by its words and the handles seen under it,
    /// anything else in part, `*` any term of its kinds; negated, the rows
    /// without one.
    #[test]
    fn a_terms_key_is_a_clause_over_the_terms() {
        let (sql, params) = build_where(&parse_query("from:Ann@Example.com"));
        assert_eq!(
            sql,
            " WHERE rowid IN (SELECT t.row_id FROM terms t WHERE t.kind IN (3, 11) \
             AND t.val_id IN (SELECT val_id FROM vals WHERE value = ? COLLATE NOCASE \
             OR value = ? COLLATE NOCASE))"
        );
        assert_eq!(params, ["email:ann@example.com", "Ann@Example.com"]);

        let (sql, params) = build_where(&parse_query(r#"author:"Data""#));
        assert!(
            sql.ends_with(
                "AND (t.val_id IN (SELECT rowid FROM vals_fts WHERE vals_fts \
                 MATCH ?) OR t.val_id IN (SELECT val_id FROM vals WHERE value IN \
                 (SELECT handle FROM names WHERE name = ? COLLATE NOCASE))))"
            ),
            "{sql}"
        );
        assert_eq!(params, ["\"Data\"", "Data"]);

        let mut q = parse_query("with:contact:c-1");
        q.terms[0].handles = Some(vec!["email:a@b.c".into(), "tel:+1555".into()]);
        let (sql, params) = build_where(&q);
        assert!(
            sql.ends_with("WHERE value IN (SELECT value FROM json_each(?))))"),
            "{sql}"
        );
        assert_eq!(params, [r#"["email:a@b.c","tel:+1555"]"#]);

        let q = parse_query("from:me").with_me_handles(&["me:self".into(), "email:a@b.c".into()]);
        let (sql, params) = build_where(&q);
        assert!(
            sql.ends_with("WHERE value IN (SELECT value FROM json_each(?))))"),
            "{sql}"
        );
        assert_eq!(params, [r#"["me:self","email:a@b.c"]"#]);

        let (sql, params) = build_where(&parse_query("-author:riker"));
        assert!(sql.starts_with(" WHERE rowid NOT IN ("), "{sql}");
        assert!(sql.contains("vals_tri MATCH ?"), "{sql}");
        assert!(sql.contains("names WHERE LOWER(name) LIKE ?"), "{sql}");
        assert_eq!(params, ["\"riker\"", "%riker%"]);

        // Too short for a trigram: every value is read.
        let (sql, params) = build_where(&parse_query("from:ri"));
        assert!(sql.contains("LOWER(value) LIKE ?"), "{sql}");
        assert!(!sql.contains("vals_tri"), "{sql}");
        assert_eq!(params, ["%ri%", "%ri%"]);

        let (sql, params) = build_where(&parse_query("recipient:*"));
        assert!(sql.contains("t.kind IN (6, 7, 9))"), "{sql}");
        assert!(params.is_empty());

        let (sql, params) = build_where(&parse_query("rating:>=4"));
        assert!(sql.contains("t.kind IN (20)"), "{sql}");
        assert_eq!(params, ["4", "5"]);

        let (sql, params) = build_where(&parse_query("rating:>5"));
        assert!(sql.contains("FROM vals WHERE 0)"), "{sql}");
        assert!(params.is_empty());
    }

    #[test]
    fn negated_filter_keeps_nulls() {
        let (sql, _) = build_where(&parse_query("-kind:Note"));
        assert!(sql.contains("(kind IS NULL OR kind != ?)"), "{sql}");
    }

    /// `change:` is `diff_status`; negated it keeps NULL, so
    /// `-change:unchanged` is a diff's moved rows and every real row.
    #[test]
    fn change_filter_is_the_diff_status_column() {
        let (sql, params) = build_where(&parse_query("change:added"));
        assert!(sql.contains("diff_status = ?"), "{sql}");
        assert_eq!(params, vec!["added".to_string()]);
        let (sql, _) = build_where(&parse_query("-change:unchanged"));
        assert!(
            sql.contains("(diff_status IS NULL OR diff_status != ?)"),
            "{sql}"
        );
    }

    /// A uuid typed without dashes (a Notion link's) or in capitals found
    /// nothing stored with them. It is stored one way, so it is compared
    /// that way, once: in the column, or for `id:` in its search term,
    /// since the column keeps the source's spelling. Any other id as typed.
    #[test]
    fn a_uuid_value_is_compared_as_it_is_stored() {
        let (sql, params) = build_where(&parse_query("id:1701D000abcd4e00A0000000000000ef"));
        assert_eq!(
            sql,
            " WHERE rowid IN (SELECT t.row_id FROM terms t WHERE t.kind = 15 \
             AND t.val_id IN (SELECT val_id FROM vals WHERE value = ?) \
             UNION SELECT row_id FROM rows WHERE uuid = ?)"
        );
        assert_eq!(params, ["1701d000-abcd-4e00-a000-0000000000ef"; 2]);
        let (sql, _) = build_where(&parse_query("-id:1701d000-abcd-4e00-a000-0000000000ef"));
        assert!(sql.starts_with(" WHERE rowid NOT IN ("), "{sql}");
        let (sql, params) = build_where(&parse_query("id:M-ncc1701-0042"));
        assert_eq!(
            sql,
            " WHERE (upstream_id = ? OR rowid IN (SELECT t.row_id FROM terms t \
             WHERE t.kind IN (26, 27) AND t.val_id IN (SELECT val_id FROM vals WHERE value = ?)))"
        );
        assert_eq!(params, ["M-ncc1701-0042"; 2]);
    }

    /// `id:` finds an email by the `Message-ID` its sender stamped on it,
    /// and a pasted one, typed as free text, does not.
    #[test]
    fn a_message_id_is_found_by_id_alone() {
        let id = "1701.0042@enterprise.example";
        let (sql, _) = build_where(&parse_query(&format!("id:{id}")));
        assert!(sql.contains("t.kind IN (26, 27) "), "{sql}");
        let (pasted, _) = build_where(&parse_query(id));
        assert!(pasted.contains("t.kind != 26 AND"), "{pasted}");
        let (sql, _) = build_where(&parse_query(&format!("-id:{id}")));
        assert!(sql.contains("AND NOT rowid IN ("), "{sql}");
    }

    /// `under:` takes a Notion page's id at the end of its slug or link,
    /// without dashes, as "Filter by Notion Page" writes it, and keeps the
    /// page and every row under it, a sub-page's and a comment's included.
    #[test]
    fn under_takes_a_page_id_at_the_end_of_its_slug() {
        let (sql, params) = build_where(&parse_query(
            "under:Away-Team-1701d000abcd4e00a0000000000000ef",
        ));
        let (by_id, by_id_params) =
            build_where(&parse_query("under:1701d000-abcd-4e00-a000-0000000000ef"));
        assert_eq!((&sql, &params), (&by_id, &by_id_params));
        assert!(sql.contains("node_descendants"), "{sql}");
        assert_eq!(params, ["1701d000-abcd-4e00-a000-0000000000ef"; 4]);
    }

    /// A pasted uuid keeps its row and its document's rows through `rows`,
    /// which no term repeats; a value in a term keeps the row that holds
    /// it, and a document's title the document's rows.
    #[test]
    fn a_pasted_id_reaches_its_row_and_its_documents_rows_through_rows() {
        let uuid = "00000000-0000-4000-8000-0000000000e0";
        let (sql, params) = build_where(&parse_query(uuid));
        assert_eq!(
            sql,
            " WHERE rowid IN (SELECT t.row_id FROM terms t WHERE t.kind != 26 AND t.val_id IN \
             (SELECT val_id FROM vals WHERE value = ? COLLATE NOCASE) \
             UNION SELECT r.row_id FROM terms t JOIN rows r ON r.doc_row_id = t.row_id \
             WHERE t.kind IN (4) AND t.kind != 26 AND t.val_id IN \
             (SELECT val_id FROM vals WHERE value = ? COLLATE NOCASE) \
             UNION SELECT row_id FROM rows WHERE uuid = ? \
             UNION SELECT r.row_id FROM rows d JOIN rows r ON r.doc_row_id = d.row_id \
             WHERE d.uuid = ?)"
        );
        assert_eq!(params, [uuid; 4]);
        let (handle, _) = build_where(&parse_query("ann@example.com"));
        assert!(!handle.contains("FROM rows WHERE uuid"), "{handle}");
    }
}
