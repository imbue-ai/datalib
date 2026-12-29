//! The search terms in the grid index: every term each `datalib_nodes` row
//! answers to (`datalib_schema::search_terms`), in the `rows`, `vals`,
//! `vals_fts`, `vals_tri` and `terms` tables. It is the grid's rows melted, one
//! indexed row per term: what each row's columns say (`search_terms_of`)
//! and what its render supplied (`supplied_terms`). The index's writer
//! rewrites a row's terms in the transaction that writes the row, so the
//! two never disagree; and the people the terms name (`names`,
//! `account_handles`) once a pass.

use anyhow::{Context, Result};
use datalib_schema::row_people::{decode_people, RowPerson};
use datalib_schema::search_terms::{
    decode_supplied, search_terms_of, stored_value, SearchTerm, SearchTermSource,
};
use datalib_sql::{sql, sql_id, Sql};
use sqlx::SqliteConnection;

/// Rewrite the terms of the nodes `uuids` names, as `datalib_nodes` holds
/// them on `conn` now: a row it no longer holds only loses its terms.
/// Says after each part how many of the rows are done, of how many: a
/// source that changed every row takes minutes here. Returns the terms
/// written.
pub(crate) async fn write_rows(
    conn: &mut SqliteConnection,
    uuids: &[String],
    mut done: impl FnMut(usize, usize),
) -> Result<usize> {
    let mut written = 0;
    let mut rows = 0;
    // A part at a time, so a source that changed every row does not hold
    // all of their terms in memory at once.
    for part in uuids.chunks(TERMS_PART) {
        written += write_part(conn, part).await?;
        rows += part.len();
        done(rows, uuids.len());
    }
    Ok(written)
}

/// The rows whose terms one statement batch rewrites.
const TERMS_PART: usize = 10_000;

async fn write_part(conn: &mut SqliteConnection, uuids: &[String]) -> Result<usize> {
    let rows = rows_by_uuid(conn, uuids).await?;
    // The batch is staged first, so the dictionary tables fill by joins
    // rather than a lookup per term. `cleared` is every row id the batch
    // rewrites: each uuid's old one, and the one `datalib_nodes` gives it now,
    // which a removed row may have held. `dropped` holds the values the
    // cleared rows used: the only ones that can have lost their last term.
    for sql in [
        sql!(
            "etl.render.terms.write_part.create_incoming",
            "CREATE TEMP TABLE IF NOT EXISTS incoming (row_id INTEGER NOT NULL, \
             kind INTEGER NOT NULL, value TEXT NOT NULL)"
        ),
        sql!(
            "etl.render.terms.write_part.create_cleared",
            "CREATE TEMP TABLE IF NOT EXISTS cleared (row_id INTEGER PRIMARY KEY)"
        ),
        sql!(
            "etl.render.terms.write_part.create_dropped",
            "CREATE TEMP TABLE IF NOT EXISTS dropped (val_id INTEGER PRIMARY KEY)"
        ),
        sql!(
            "etl.render.terms.empty_incoming",
            "DELETE FROM temp.incoming"
        ),
        sql!("etl.render.terms.empty_cleared", "DELETE FROM temp.cleared"),
        sql!("etl.render.terms.empty_dropped", "DELETE FROM temp.dropped"),
    ] {
        sql.query().execute(&mut *conn).await?;
    }
    let uuids_json = serde_json::to_string(uuids)?;
    for sql in [
        sql!(
            "etl.render.terms.stage_cleared_term_rows",
            "INSERT OR IGNORE INTO temp.cleared SELECT row_id FROM rows \
             WHERE uuid IN (SELECT value FROM json_each(?))"
        ),
        sql!(
            "etl.render.terms.stage_cleared_grid_rows",
            "INSERT OR IGNORE INTO temp.cleared SELECT rowid FROM datalib_nodes \
             WHERE uuid IN (SELECT value FROM json_each(?))"
        ),
    ] {
        sql.query().bind(&uuids_json).execute(&mut *conn).await?;
    }
    for sql in [
        sql!(
            "etl.render.terms.write_part.insert_temp",
            "INSERT OR IGNORE INTO temp.dropped SELECT t.val_id FROM terms t \
             WHERE t.row_id IN (SELECT row_id FROM temp.cleared)"
        ),
        sql!(
            "etl.render.terms.write_part.delete_terms",
            "DELETE FROM terms WHERE row_id IN (SELECT row_id FROM temp.cleared)"
        ),
        sql!(
            "etl.render.terms.write_part.delete_rows",
            "DELETE FROM rows WHERE row_id IN (SELECT row_id FROM temp.cleared)"
        ),
        sql!(
            "etl.render.terms.write_part.delete_row_people",
            "DELETE FROM row_people INDEXED BY row_people_by_row \
             WHERE row_id IN (SELECT row_id FROM temp.cleared)"
        ),
        sql!(
            "etl.render.terms.write_part.delete_row_sources",
            "DELETE FROM row_sources WHERE row_id IN (SELECT row_id FROM temp.cleared)"
        ),
    ] {
        sql.query().execute(&mut *conn).await?;
    }
    sql!(
        "etl.render.terms.insert_rows_from_grid",
        "INSERT INTO rows (row_id, uuid, doc_row_id, is_document) \
         SELECT g.rowid, g.uuid, d.rowid, g.is_document FROM datalib_nodes g \
         LEFT JOIN datalib_nodes d ON d.uuid = g.document_uuid \
         WHERE g.uuid IN (SELECT value FROM json_each(?))"
    )
    .query()
    .bind(&uuids_json)
    .execute(&mut *conn)
    .await?;
    write_row_people(conn, &rows).await?;
    sql!(
        "etl.render.terms.write_part.insert_row_sources",
        "INSERT INTO row_sources (row_id, source_id) \
         SELECT g.rowid, g.source_id FROM datalib_nodes g WHERE g.rowid IN (\
           SELECT p.row_id FROM row_people p INDEXED BY row_people_by_row \
            WHERE p.row_id IN (SELECT row_id FROM temp.cleared))"
    )
    .query()
    .execute(&mut *conn)
    .await
    .context("write the sources of the rows that name people")?;
    let terms = every_term(&rows)?;
    for chunk in terms.chunks(CHUNK) {
        // Audited: three placeholders per term, every value bound.
        let sql = Sql::dynamic(
            sql_id!("etl.render.terms.stage_incoming_terms"),
            format!(
                "INSERT INTO temp.incoming (row_id, kind, value) VALUES {}",
                placeholders(chunk.len(), 3)
            ),
        );
        let mut q = sql.query();
        for (row, term) in chunk {
            q = q
                .bind(row.row_id)
                .bind(i64::from(term.kind.code()))
                .bind(&term.value);
        }
        q.execute(&mut *conn).await?;
    }
    // New values take keys above every one there now, so the index
    // picks up exactly these.
    let floor: i64 = sql!(
        "etl.render.terms.read_max_val_id",
        "SELECT coalesce(max(val_id), 0) FROM vals"
    )
    .query_scalar()
    .fetch_one(&mut *conn)
    .await?;
    // `WHERE true`: an upsert's SELECT needs a WHERE to parse.
    sql!(
        "etl.render.terms.insert_new_vals",
        "INSERT INTO vals (value) SELECT DISTINCT value FROM temp.incoming WHERE true \
         ON CONFLICT (value) DO NOTHING"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    for sql in [
        sql!(
            "etl.render.terms.write_part.insert_vals_fts",
            "INSERT INTO vals_fts (rowid, value) SELECT val_id, value FROM vals WHERE val_id > ?"
        ),
        sql!(
            "etl.render.terms.write_part.insert_vals_tri",
            "INSERT INTO vals_tri (rowid, value) SELECT val_id, value FROM vals WHERE val_id > ?"
        ),
    ] {
        sql.query().bind(floor).execute(&mut *conn).await?;
    }
    for sql in [
        sql!(
            "etl.render.terms.write_part.insert_terms",
            "INSERT OR IGNORE INTO terms (val_id, kind, row_id) \
             SELECT v.val_id, i.kind, i.row_id FROM temp.incoming i \
             JOIN vals v ON v.value = i.value"
        ),
        // Seeks `terms`' key: `val_id IN (SELECT …)` reads every term.
        sql!(
            "etl.render.terms.keep_dropped_values_still_used",
            "DELETE FROM temp.dropped WHERE EXISTS \
             (SELECT 1 FROM terms t WHERE t.val_id = dropped.val_id)"
        ),
        sql!(
            "etl.render.terms.write_part.delete_vals_fts",
            "DELETE FROM vals_fts WHERE rowid IN (SELECT val_id FROM temp.dropped)"
        ),
        sql!(
            "etl.render.terms.write_part.delete_vals_tri",
            "DELETE FROM vals_tri WHERE rowid IN (SELECT val_id FROM temp.dropped)"
        ),
        sql!(
            "etl.render.terms.write_part.delete_vals",
            "DELETE FROM vals WHERE val_id IN (SELECT val_id FROM temp.dropped)"
        ),
    ] {
        sql.query().execute(&mut *conn).await?;
    }
    Ok(terms.len())
}

/// Each of `rows`' people, one line apiece: who the row names besides its
/// author, and the name it showed beside them.
async fn write_row_people(conn: &mut SqliteConnection, rows: &[SearchTermSource]) -> Result<()> {
    let mut lines: Vec<(i64, RowPerson)> = Vec::new();
    for row in rows {
        lines.extend(people_of(row)?.into_iter().map(|p| (row.row_id, p)));
    }
    for chunk in lines.chunks(CHUNK) {
        // Audited: four placeholders per line, every value bound.
        let sql = Sql::dynamic(
            sql_id!("etl.render.terms.insert_row_people"),
            format!(
                "INSERT INTO row_people (row_id, role, handle, name) VALUES {}",
                placeholders(chunk.len(), 4)
            ),
        );
        let mut q = sql.query();
        for (row_id, person) in chunk {
            q = q
                .bind(row_id)
                .bind(person.role.as_str())
                .bind(&person.handle)
                .bind(&person.name);
        }
        q.execute(&mut *conn)
            .await
            .context("write the row people")?;
    }
    Ok(())
}

/// Fill `row_sources` from the rows the index holds when it is empty and
/// `row_people` is not: after a build added it or changed its shape.
/// Whether it did.
pub(crate) async fn fill_row_sources_when_empty(conn: &mut SqliteConnection) -> Result<bool> {
    let empty: bool = sql!(
        "etl.render.terms.row_sources_is_empty_beside_people",
        "SELECT NOT EXISTS (SELECT 1 FROM row_sources) AND EXISTS (SELECT 1 FROM row_people)"
    )
    .query_scalar()
    .fetch_one(&mut *conn)
    .await?;
    if !empty {
        return Ok(false);
    }
    sql!(
        "etl.render.terms.fill_row_sources",
        "INSERT INTO row_sources (row_id, source_id) \
         SELECT g.rowid, g.source_id FROM datalib_nodes g \
          WHERE g.rowid IN (SELECT row_id FROM row_people)"
    )
    .query()
    .execute(&mut *conn)
    .await
    .context("fill the sources of the rows that name people")?;
    Ok(true)
}

fn people_of(row: &SearchTermSource) -> Result<Vec<RowPerson>> {
    match row.people.as_deref() {
        Some(json) => decode_people(json)
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("node {}", row.uuid)),
        None => Ok(Vec::new()),
    }
}

/// Every `(handle, name)` pair a row showed: its author's, read from
/// `nodes_by_author_name` alone, and the rest, from `row_people_by_handle`
/// alone. Pinned, so a dropped or renamed index fails the pass instead of
/// reading every row (#1803).
const SHOWN: Sql = sql!(
    "etl.render.terms.list_names_shown",
    "SELECT DISTINCT author_handle, trim(author) FROM datalib_nodes INDEXED BY nodes_by_author_name \
      WHERE author_handle > '' AND author > '' \
        AND trim(author_handle) > '' AND trim(author) > '' \
     UNION \
     SELECT DISTINCT handle, name FROM row_people INDEXED BY row_people_by_handle \
      WHERE handle IS NOT NULL AND name IS NOT NULL"
);

/// Each handle with every name it was seen under: the name a row showed
/// beside it (`row_people`), and every name a card (`contact_records`)
/// gives for each handle it holds; and the handles of each source's own
/// account, which its documents name (`PersonRole::Account`) or its card
/// for the owner marks. Written whole: a few thousand rows, read from the
/// distinct names and cards, and from the account lines, one or two per
/// document of a source that names its account.
pub(crate) async fn write_people(conn: &mut SqliteConnection) -> Result<PeopleWritten> {
    let started = std::time::Instant::now();
    let shown: Vec<(String, String)> = SHOWN
        .query_as()
        .fetch_all(&mut *conn)
        .await
        .context("read the names rows showed")?;
    let shown_ms = millis_since(started);
    let contacts: Vec<(String, String)> = sql!(
        "etl.render.terms.list_contact_handles_with_json",
        "SELECT h.handle, r.contact_json FROM contact_record_handles h \
         JOIN contact_records r ON r.record_id = h.record_id"
    )
    .query_as()
    .fetch_all(&mut *conn)
    .await
    .context("read the source contacts")?;
    let named: Vec<(String, String)> = sql!(
        "etl.render.terms.list_account_lines",
        "SELECT DISTINCT p.handle, g.source_id \
           FROM row_people p INDEXED BY row_people_accounts \
           JOIN datalib_nodes g ON g.rowid = p.row_id \
          WHERE p.role = 'account'"
    )
    .query_as()
    .fetch_all(&mut *conn)
    .await
    .context("read the handles documents name as their account's")?;
    let contacts_ms = millis_since(started) - shown_ms;
    let mut accounts = account_handles(&contacts);
    accounts.extend(named);
    let names = names_seen_under(shown, &contacts);
    sql!("etl.render.terms.clear_names", "DELETE FROM names")
        .query()
        .execute(&mut *conn)
        .await?;
    let pairs: Vec<&(String, String)> = names.iter().collect();
    for chunk in pairs.chunks(CHUNK) {
        // Audited: a placeholder pair per name, every value bound.
        let sql = Sql::dynamic(
            sql_id!("etl.render.terms.insert_names"),
            format!(
                "INSERT INTO names (handle, name) VALUES {}",
                placeholders(chunk.len(), 2)
            ),
        );
        let mut q = sql.query();
        for (handle, name) in chunk {
            q = q.bind(handle).bind(name);
        }
        q.execute(&mut *conn).await.context("write the names")?;
    }
    sql!(
        "etl.render.terms.clear_account_handles",
        "DELETE FROM account_handles"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    for (handle, source_id) in &accounts {
        sql!(
            "etl.render.terms.insert_account_handle",
            "INSERT INTO account_handles (handle, source_id) VALUES (?, ?)"
        )
        .query()
        .bind(handle)
        .bind(source_id)
        .execute(&mut *conn)
        .await
        .context("write the account handles")?;
    }
    Ok(PeopleWritten {
        shown_ms,
        contacts_ms,
        names: names.len(),
    })
}

/// What [`write_people`] did, for its caller's log line.
pub(crate) struct PeopleWritten {
    pub shown_ms: u64,
    pub contacts_ms: u64,
    pub names: usize,
}

fn millis_since(t: std::time::Instant) -> u64 {
    u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// The `(handle, source_id)` pairs of each card marked as the account
/// (`NormalizedContact::account`), beside the source that says so.
pub fn account_handles(
    contacts: &[(String, String)],
) -> std::collections::BTreeSet<(String, String)> {
    contacts
        .iter()
        // `account` is written only when true; most records skip the parse.
        .filter(|(_, json)| json.contains("\"account\""))
        .filter_map(|(handle, json)| {
            let contact: datalib_contact_schema::NormalizedContact =
                serde_json::from_str(json).ok()?;
            contact.account.then(|| (handle.clone(), contact.source_id))
        })
        .collect()
}

/// The `(handle, name)` pairs [`write_people`] keeps: the names rows
/// showed, then each source contact's names (`NormalizedContact::names`)
/// for each of its handles. A record this build cannot read gives no
/// names.
pub fn names_seen_under(
    shown: Vec<(String, String)>,
    contacts: &[(String, String)],
) -> std::collections::BTreeSet<(String, String)> {
    let mut out: std::collections::BTreeSet<(String, String)> = std::collections::BTreeSet::new();
    let mut unread = 0usize;
    for (handle, name) in shown {
        // `Will Riker <riker@…>` beside riker@… names `Will Riker`.
        let name = match datalib_handle::Handle::parse(&handle) {
            Some(h) => h.name_in(&name).to_string(),
            None => name.trim().to_string(),
        };
        // A name that is another handle (a forged `From`) is not a name
        // for this one; a card's names were cleaned at render
        // (`crate::names`).
        let anothers =
            datalib_handle::Handle::spelled_by(&name).is_some_and(|h| h.as_str() != handle);
        if !anothers {
            out.insert((handle, name));
        }
    }
    for (handle, json) in contacts {
        match serde_json::from_str::<datalib_contact_schema::NormalizedContact>(json) {
            Ok(contact) => {
                for name in contact.names {
                    out.insert((handle.clone(), name.trim().to_string()));
                }
            }
            Err(_) => unread += 1,
        }
    }
    if unread > 0 {
        tracing::warn!(
            unread,
            "source contacts this build cannot read gave no names"
        );
    }
    out.retain(|(_, name)| !name.is_empty());
    out
}

/// The rows behind `uuids` that the grid still holds; a removed row has
/// none, and only loses its terms.
async fn rows_by_uuid(
    conn: &mut SqliteConnection,
    uuids: &[String],
) -> Result<Vec<SearchTermSource>> {
    // Audited: the columns are `SearchTermSource`'s own constant; the
    // uuids are bound.
    Sql::dynamic(
        sql_id!("etl.render.terms.read_datalib_nodes_for_terms"),
        format!(
            "SELECT {} FROM datalib_nodes WHERE uuid IN (SELECT value FROM json_each(?))",
            SearchTermSource::COLUMNS,
        ),
    )
    .query_as::<SearchTermSource>()
    .bind(serde_json::to_string(uuids)?)
    .fetch_all(&mut *conn)
    .await
    .context("read changed datalib_nodes")
}

/// Every term of `rows`: what each derives from its columns, then what
/// its render supplied, then the people it names.
fn every_term(rows: &[SearchTermSource]) -> Result<Vec<(&SearchTermSource, SearchTerm)>> {
    let mut out = Vec::new();
    for row in rows {
        let supplied = match row.supplied_terms.as_deref() {
            Some(json) => decode_supplied(json)
                .map_err(anyhow::Error::msg)
                .with_context(|| format!("node {}", row.uuid))?,
            None => Vec::new(),
        };
        let people = people_of(row)?;
        let supplied = supplied
            .into_iter()
            .chain(people.iter().filter_map(RowPerson::term))
            .map(|t| SearchTerm::new(t.kind, stored_value(t.kind, &t.value)));
        out.extend(
            search_terms_of(row)
                .into_iter()
                .chain(supplied)
                .map(|t| (row, t)),
        );
    }
    Ok(out)
}

/// Values per statement, under SQLite's bound-parameter limit at three a
/// term.
const CHUNK: usize = 500;

fn placeholders(rows: usize, per_row: usize) -> String {
    vec![format!("({})", vec!["?"; per_row].join(", ")); rows].join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid_index::{apply_one, delete_documents, open_index, RenderedDocument, WriteLock};
    use datalib_schema::datalib_nodes::DatalibNode;
    use datalib_schema::providers::Provider;
    use datalib_schema::search_terms::SearchTermKind;

    use datalib_sql::{test_sql, test_sql_id, Sql};
    /// The account's handles are those of the source contacts marked as
    /// the account, every handle each ties to them; no other record's.
    #[test]
    fn the_accounts_handles_are_its_marked_contacts() {
        use datalib_contact_schema::{ContactKind, NormalizedContact};
        let mut picard = NormalizedContact::new("slack", "U_PICARD", ContactKind::Person);
        picard.account = true;
        let picard = serde_json::to_string(&picard).unwrap();
        let riker = NormalizedContact::new("slack", "U_RIKER", ContactKind::Person);
        let riker = serde_json::to_string(&riker).unwrap();
        let accounts = account_handles(&[
            ("slack:T/U_PICARD".into(), picard.clone()),
            ("email:picard@e.org".into(), picard),
            ("slack:T/U_RIKER".into(), riker),
            ("email:x@e.org".into(), "{not a contact \"account\"".into()),
        ]);
        let pairs: Vec<(&str, &str)> = accounts
            .iter()
            .map(|(h, s)| (h.as_str(), s.as_str()))
            .collect();
        assert_eq!(
            pairs,
            [
                ("email:picard@e.org", "slack"),
                ("slack:T/U_PICARD", "slack")
            ]
        );
    }

    /// A handle is known by every name it was seen under: what its rows
    /// show beside it, less the address a header writes after the name,
    /// and each name a card gives; a blank name, a name that is someone
    /// else's address, or a card this build cannot read, adds none.
    #[test]
    fn a_handle_is_known_by_every_name_it_was_seen_under() {
        use datalib_contact_schema::{ContactKind, NormalizedContact};
        let mut riker = NormalizedContact::new("slack", "U_RIKER", ContactKind::Person);
        riker.names = vec!["Will Riker".into(), "  ".into(), "Number One".into()];
        let json = serde_json::to_string(&riker).unwrap();
        let names = names_seen_under(
            vec![
                ("email:riker@e.org".into(), "William Riker".into()),
                ("email:riker@e.org".into(), "Will R. <Riker@e.org>".into()),
                ("email:q@e.org".into(), "\"picard@e.org\" <q@e.org>".into()),
            ],
            &[
                ("slack:T/U_RIKER".into(), json.clone()),
                ("email:riker@e.org".into(), json),
                ("email:x@e.org".into(), "{not a contact".into()),
            ],
        );
        let pairs: Vec<(&str, &str)> = names
            .iter()
            .map(|(h, n)| (h.as_str(), n.as_str()))
            .collect();
        assert_eq!(
            pairs,
            [
                ("email:riker@e.org", "Number One"),
                ("email:riker@e.org", "Will R."),
                ("email:riker@e.org", "Will Riker"),
                ("email:riker@e.org", "William Riker"),
                ("slack:T/U_RIKER", "Number One"),
                ("slack:T/U_RIKER", "Will Riker"),
            ]
        );
    }

    /// A document of one row: its uuid, its author's handle, its title.
    fn doc(uuid: &str, handle: &str, title: &str) -> RenderedDocument {
        let row = DatalibNode::builder()
            .uuid(uuid)
            .provider(Provider::Claude)
            .kind(datalib_schema::kinds::Kind::new("Chat"))
            .source_label("Claude")
            .is_document(true)
            .item_count(Some(1))
            .created_at(Some("2026-01-01T09:00:00+00:00".to_string()))
            .name(Some(title.to_string()))
            .author_handle(Some(handle.to_string()))
            .words("")
            .document_uuid(Some(uuid.to_string()))
            .build()
            .unwrap();
        RenderedDocument {
            heading: None,
            document_uuid: uuid.to_string(),
            source_id: "enterprise".into(),
            rows: vec![row],
            sections: Vec::new(),
            front: Default::default(),
            edges: Vec::new(),
            contact: None,
            filings: Vec::new(),
            photos: Vec::new(),
            track: Vec::new(),
            images: Vec::new(),
            problems: Vec::new(),
        }
    }

    struct Grid {
        _dir: tempfile::TempDir,
        pool: sqlx::SqlitePool,
    }

    impl Grid {
        async fn new() -> Grid {
            let dir = tempfile::tempdir().unwrap();
            let pool = open_index(&datalib_core::layout::grid_index_db(dir.path()))
                .await
                .unwrap();
            Grid { _dir: dir, pool }
        }

        async fn seal(&self, put: &[RenderedDocument], remove: &[&str]) {
            let lock = WriteLock::for_index(self.pool.clone());
            for md in put {
                apply_one(&lock, md).await.unwrap();
            }
            for md in remove {
                delete_documents(&lock, &[md.to_string()]).await.unwrap();
            }
            crate::grid_index::seal(&lock).await.unwrap();
        }

        /// The `(uuid, kind)` of every term matching `value` exactly.
        async fn matching(&self, value: &str) -> Vec<(String, String)> {
            let coded: Vec<(String, i64)> = test_sql!(
                "SELECT r.uuid, t.kind FROM vals_fts JOIN terms t ON t.val_id = vals_fts.rowid \
                 JOIN rows r ON r.row_id = t.row_id WHERE vals_fts MATCH ?"
            )
            .query_as()
            .bind(format!("\"{value}\""))
            .fetch_all(&self.pool)
            .await
            .unwrap();
            let mut hits: Vec<(String, String)> = coded
                .into_iter()
                .map(|(uuid, code)| {
                    let kind = SearchTermKind::from_code(code).expect("a known kind");
                    (uuid, kind.as_str().to_string())
                })
                .collect();
            hits.sort();
            hits
        }

        /// Whether the dictionary still holds `value` at all.
        async fn holds(&self, value: &str) -> bool {
            let n: i64 = test_sql!("SELECT COUNT(*) FROM vals WHERE value = ?")
                .query_scalar()
                .bind(value)
                .fetch_one(&self.pool)
                .await
                .unwrap();
            n > 0
        }
    }

    fn hit(uuid: &str, kind: &str) -> (String, String) {
        (uuid.to_string(), kind.to_string())
    }

    /// #1803: the authors were read by scanning `datalib_nodes`, every row's
    /// text with them, on each pass. The names rows showed must come from
    /// their index alone.
    #[tokio::test]
    async fn the_names_shown_are_read_from_their_index_alone() {
        let g = Grid::new().await;
        // Audited: a constant statement of ours.
        let rows: Vec<(i64, i64, i64, String)> =
            Sql::dynamic(test_sql_id!(), format!("EXPLAIN QUERY PLAN {SHOWN}"))
                .query_as()
                .fetch_all(&g.pool)
                .await
                .unwrap();
        let plan: Vec<String> = rows.into_iter().map(|r| r.3).collect();
        assert!(
            plan.iter()
                .any(|p| p.contains("row_people USING COVERING INDEX row_people_by_handle")),
            "{plan:?}"
        );
        assert!(!plan.iter().any(|p| p == "SCAN row_people"), "{plan:?}");
        assert!(
            plan.iter()
                .any(|p| p.contains("datalib_nodes USING COVERING INDEX nodes_by_author_name")),
            "{plan:?}"
        );
    }

    /// A forged `From: "picard@enterprise.org" <q@continuum.test>` made
    /// the row's author Picard's address, and the index then knew Q by
    /// that name. The row still shows what the message said.
    #[tokio::test]
    async fn an_author_that_is_another_handle_names_nobody() {
        let g = Grid::new().await;
        let q = "email:q@continuum.test";
        let mut forged = doc("c-f", q, "Orders");
        forged.rows[0].author = Some("picard@enterprise.org".into());
        let mut own = doc("c-q", q, "Orders");
        own.rows[0].author = Some("Q".into());
        let mut bare = doc("c-b", q, "Orders");
        bare.rows[0].author = Some("q@continuum.test".into());
        g.seal(&[forged, own, bare], &[]).await;
        let names: Vec<String> = test_sql!("SELECT name FROM names WHERE handle = ? ORDER BY name")
            .query_scalar()
            .bind(q)
            .fetch_all(&g.pool)
            .await
            .unwrap();
        assert_eq!(names, ["Q", "q@continuum.test"]);
    }

    #[tokio::test]
    async fn a_row_is_found_by_its_terms_once_it_is_written() {
        let g = Grid::new().await;
        let (a, b) = (
            doc("c-a", "email:ann@example.com", "Away team"),
            doc("c-b", "email:bo@example.com", "Bridge"),
        );
        g.seal(&[a, b], &[]).await;
        assert_eq!(
            g.matching("email:ann@example.com").await,
            [hit("c-a", "from")]
        );
        assert_eq!(g.matching("Bridge").await, [hit("c-b", "title")]);
        assert_eq!(g.matching("c-b").await, [], "a row's own uuid is no term");
    }

    /// A write rewrites the terms of the rows it changed: a value no row
    /// uses any more goes, and a row written again unchanged keeps its own.
    #[tokio::test]
    async fn only_the_rows_that_changed_have_their_terms_rewritten() {
        let g = Grid::new().await;
        let kept = doc("c-k", "email:kit@example.com", "Kept");
        g.seal(
            &[
                doc("c-a", "email:ann@example.com", "Away team"),
                doc("c-b", "email:bo@example.com", "Bridge"),
                kept.clone(),
            ],
            &[],
        )
        .await;

        g.seal(
            &[
                doc("c-a", "email:ann@example.org", "Away team"),
                doc("c-c", "email:cy@example.com", "Cargo"),
                kept,
            ],
            &["c-b"],
        )
        .await;
        assert_eq!(g.matching("email:ann@example.com").await, Vec::new());
        assert_eq!(
            g.matching("email:ann@example.org").await,
            [hit("c-a", "from")]
        );
        assert_eq!(g.matching("c-b").await, Vec::new());
        assert_eq!(
            g.matching("email:cy@example.com").await,
            [hit("c-c", "from")]
        );
        assert_eq!(
            g.matching("email:kit@example.com").await,
            [hit("c-k", "from")]
        );
        assert!(
            !g.holds("email:ann@example.com").await,
            "a value no row uses any more stays"
        );
        assert!(!g.holds("Bridge").await, "a removed row's title stays");
        assert!(g.holds("Kept").await);
    }

    /// A row's people reach `row_people` with the name it showed, and the
    /// search's `names` with them, the author's from the row itself, which
    /// writes no line; they leave with the row, so a name nobody shows any
    /// more is gone.
    #[tokio::test]
    async fn a_rows_people_come_and_go_with_it() {
        use datalib_schema::row_people::PersonRole;
        let g = Grid::new().await;
        let riker = "email:riker@enterprise.org";
        let mut a = doc("c-a", "email:picard@enterprise.org", "Away team");
        a.rows[0].author = Some("Jean-Luc Picard".into());
        a.rows[0].set_people([
            RowPerson::new(PersonRole::To, Some(riker.into()), Some("Will Riker")).unwrap(),
            RowPerson::new(PersonRole::Mentioned, Some("slack:T/U_DATA".into()), None).unwrap(),
        ]);
        g.seal(&[a, doc("c-b", "email:troi@enterprise.org", "Bridge")], &[])
            .await;
        let lines = || async {
            test_sql!(
                "SELECT coalesce(r.uuid, 'no row'), p.role, p.handle, p.name FROM row_people p \
                 LEFT JOIN rows r ON r.row_id = p.row_id ORDER BY 1, 2"
            )
            .query_as::<(String, String, Option<String>, Option<String>)>()
            .fetch_all(&g.pool)
            .await
            .unwrap()
        };
        let line = |uuid: &str, role: &str, handle: &str, name: Option<&str>| {
            (
                uuid.to_string(),
                role.to_string(),
                Some(handle.to_string()),
                name.map(str::to_string),
            )
        };
        assert_eq!(
            lines().await,
            [
                line("c-a", "mentioned", "slack:T/U_DATA", None),
                line("c-a", "to", riker, Some("Will Riker")),
            ]
        );
        assert_eq!(g.matching(riker).await, [hit("c-a", "to")]);
        let pool = &g.pool;
        let names_of = |handle: &'static str| async move {
            test_sql!("SELECT name FROM names WHERE handle = ?")
                .query_scalar::<String>()
                .bind(handle)
                .fetch_all(pool)
                .await
                .unwrap()
        };
        assert_eq!(names_of("email:riker@enterprise.org").await, ["Will Riker"]);
        assert_eq!(
            names_of("email:picard@enterprise.org").await,
            ["Jean-Luc Picard"]
        );

        g.seal(&[], &["c-a"]).await;
        assert_eq!(lines().await, []);
        for gone in ["email:riker@enterprise.org", "email:picard@enterprise.org"] {
            assert_eq!(names_of(gone).await, Vec::<String>::new(), "{gone}");
        }
    }

    /// `row_sources` has the source of each row with a line in
    /// `row_people`, and no other: a row with nobody in it has none, one
    /// another source takes over says so, and one removed goes.
    #[tokio::test]
    async fn the_sources_of_rows_that_name_people_follow_the_rows() {
        use datalib_schema::row_people::PersonRole;
        let g = Grid::new().await;
        let to = |source: &str, uuid: &str| {
            let mut md = doc(uuid, "email:picard@enterprise.org", "Away team");
            md.source_id = source.into();
            md.rows[0].set_people([RowPerson::new(
                PersonRole::To,
                Some("email:riker@enterprise.org".into()),
                None,
            )
            .unwrap()]);
            md
        };
        let sources = || async {
            test_sql!(
                "SELECT coalesce(r.uuid, 'no row'), s.source_id FROM row_sources s \
                 LEFT JOIN rows r ON r.row_id = s.row_id ORDER BY 1"
            )
            .query_as::<(String, String)>()
            .fetch_all(&g.pool)
            .await
            .unwrap()
        };
        let of = |uuid: &str, source: &str| (uuid.to_string(), source.to_string());

        let nobody = doc("c-c", "email:troi@enterprise.org", "Bridge");
        g.seal(&[to("mail", "c-a"), to("mail", "c-b"), nobody], &[])
            .await;
        assert_eq!(sources().await, [of("c-a", "mail"), of("c-b", "mail")]);

        g.seal(&[to("slack", "c-a")], &[]).await;
        assert_eq!(sources().await, [of("c-a", "slack"), of("c-b", "mail")]);

        g.seal(&[], &["c-b"]).await;
        assert_eq!(sources().await, [of("c-a", "slack")]);
    }

    fn supplied(md: &mut RenderedDocument, terms: &[(SearchTermKind, &str)]) {
        md.rows[0].set_supplied_terms(terms.iter().map(|(k, v)| SearchTerm::new(*k, *v)));
    }

    /// A render's own terms (an email's To, its labels) reach the index,
    /// and a write in which only they changed rewrites them: they are part
    /// of the row, so the row changed.
    #[tokio::test]
    async fn a_renders_supplied_terms_are_written_and_follow_its_rerender() {
        use SearchTermKind::{Cc, Label, To};
        let g = Grid::new().await;
        let mut a = doc("c-a", "email:ann@example.com", "Away team");
        supplied(&mut a, &[(To, "email:bo@example.com"), (Label, "Inbox")]);
        g.seal(&[a.clone()], &[]).await;
        assert_eq!(g.matching("email:bo@example.com").await, [hit("c-a", "to")]);
        assert_eq!(g.matching("Inbox").await, [hit("c-a", "label")]);

        supplied(
            &mut a,
            &[(To, "email:bo@example.com"), (Cc, "email:cy@example.com")],
        );
        g.seal(&[a], &[]).await;
        assert_eq!(g.matching("Inbox").await, Vec::new());
        assert_eq!(g.matching("email:cy@example.com").await, [hit("c-a", "cc")]);
        assert_eq!(g.matching("email:bo@example.com").await, [hit("c-a", "to")]);

        g.seal(&[], &["c-a"]).await;
        assert_eq!(g.matching("email:bo@example.com").await, Vec::new());
    }
}
