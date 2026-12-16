//! The cards the documents are, as the grid index holds them: one record
//! per document that is a person's or a group's card (an address book's,
//! a profile, a chat source's `People`), with a `record_id` its handles
//! and numbers name. A chat carries no record of anyone; who it names is
//! `row_people`. How much they wrote is not here either: the grid's rows
//! say it (`grid_index::AUTHORS_INDEX`).

use anyhow::{Context, Result};
use datalib_contact_schema::NormalizedContact;
use datalib_sql::{sql, sql_id, Sql};
use sqlx::{Row, SqliteConnection};

pub(super) const DDL: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS contact_records (record_id INTEGER PRIMARY KEY, \
     document_uuid TEXT NOT NULL UNIQUE, source_id TEXT NOT NULL, \
     contact_key TEXT NOT NULL, name TEXT, contact_json TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS contact_record_handles (record_id INTEGER NOT NULL, \
     handle TEXT NOT NULL, PRIMARY KEY (record_id, handle)) WITHOUT ROWID",
    // A number a record writes without its country code, which makes no
    // handle: its digits (`datalib_handle::home_digits`).
    "CREATE TABLE IF NOT EXISTS contact_record_numbers (record_id INTEGER NOT NULL, \
     digits TEXT NOT NULL, PRIMARY KEY (record_id, digits)) WITHOUT ROWID",
    // The render commit each source's contacts are in line with: the
    // grid's cursor's, written with it, or absent when these tables were
    // made new and the source's contacts are still to be written
    // (`grid_index::Part`).
    "CREATE TABLE IF NOT EXISTS contact_cursors (source_id TEXT PRIMARY KEY, \
     store_commit TEXT NOT NULL)",
];

/// Whether `table` is one of these: an older build's included, by name.
/// `document_contacts` is an older build's, dropped with them.
pub(super) fn holds(table: &str) -> bool {
    table.starts_with("contact_") || table == "document_contacts"
}

/// The commit each source's contacts were last brought in line with.
pub(super) async fn cursors(
    pool: &sqlx::SqlitePool,
) -> Result<std::collections::HashMap<String, String>> {
    let rows: Vec<(String, String)> = sql!(
        "etl.render.grid.list_contact_cursors",
        "SELECT source_id, store_commit FROM contact_cursors"
    )
    .query_as()
    .fetch_all(pool)
    .await
    .context("read where each source's contacts stand")?;
    Ok(rows.into_iter().collect())
}

/// Records that `source_id`'s contacts are in line with `commit`; `None`
/// deletes the source's row in `contact_cursors`.
pub(super) async fn set_cursor(
    conn: &mut SqliteConnection,
    source_id: &str,
    commit: Option<&str>,
) -> Result<()> {
    let done = match commit {
        Some(commit) => {
            sql!(
                "etl.render.grid.upsert_contact_cursor",
                "INSERT INTO contact_cursors (source_id, store_commit) VALUES (?, ?) \
                 ON CONFLICT (source_id) DO UPDATE SET store_commit = excluded.store_commit"
            )
            .query()
            .bind(source_id)
            .bind(commit)
            .execute(&mut *conn)
            .await
        }
        None => {
            sql!(
                "etl.render.grid.delete_contact_cursor",
                "DELETE FROM contact_cursors WHERE source_id = ?"
            )
            .query()
            .bind(source_id)
            .execute(&mut *conn)
            .await
        }
    };
    done.with_context(|| format!("record where {source_id}'s contacts stand"))?;
    Ok(())
}

pub(super) const INDEXES: &[&str] = &[
    // A chip asks who a handle is.
    "CREATE INDEX IF NOT EXISTS contact_record_handles_by_handle \
     ON contact_record_handles (handle)",
    // The numbers that may be one, read by the last digits they share
    // (`datalib_handle::SHARED_DIGITS`): the full ones, and those without
    // a country code.
    "CREATE INDEX IF NOT EXISTS contact_record_handles_by_last_digits \
     ON contact_record_handles (substr(handle, -7)) WHERE substr(handle, 1, 4) = 'tel:'",
    "CREATE INDEX IF NOT EXISTS contact_record_numbers_by_last_digits \
     ON contact_record_numbers (substr(digits, -7))",
];

/// What removes the records of the documents in the JSON array `?`, with
/// their handles and numbers, each found by its key.
pub(crate) const DELETE_OF_DOCUMENTS: &[Sql] = &[
    sql!(
        "etl.render.grid.delete_contact_handles_of_documents",
        "DELETE FROM contact_record_handles WHERE record_id IN \
         (SELECT record_id FROM contact_records \
           INDEXED BY sqlite_autoindex_contact_records_1 \
           WHERE document_uuid IN (SELECT value FROM json_each(?)))"
    ),
    sql!(
        "etl.render.grid.delete_contact_numbers_of_documents",
        "DELETE FROM contact_record_numbers WHERE record_id IN \
         (SELECT record_id FROM contact_records \
           INDEXED BY sqlite_autoindex_contact_records_1 \
           WHERE document_uuid IN (SELECT value FROM json_each(?)))"
    ),
    sql!(
        "etl.render.grid.delete_contacts_of_documents",
        "DELETE FROM contact_records INDEXED BY sqlite_autoindex_contact_records_1 \
          WHERE document_uuid IN (SELECT value FROM json_each(?))"
    ),
];

/// Records each document's card, `(document_uuid, contact)`, with its
/// handles and its numbers. The documents' earlier records are already
/// gone ([`DELETE_OF_DOCUMENTS`]).
pub(super) async fn insert_page(
    conn: &mut SqliteConnection,
    cards: &[(&str, &NormalizedContact)],
) -> Result<()> {
    let records = cards
        .iter()
        .map(|(md, c)| {
            let json = serde_json::to_string(c).context("serialize a contact record")?;
            Ok((*md, *c, json))
        })
        .collect::<Result<Vec<_>>>()?;
    let made: std::collections::HashMap<String, i64> = datalib_sql::values::fetch(
        conn,
        sql_id!("etl.render.grid.insert_contact_records"),
        "INSERT INTO contact_records \
         (document_uuid, source_id, contact_key, name, contact_json)",
        5,
        "RETURNING document_uuid, record_id",
        &records,
        |q, (md, c, json)| {
            q.bind(*md)
                .bind(&c.source_id)
                .bind(&c.key)
                .bind(c.name())
                .bind(json)
        },
    )
    .await
    .context("record the cards")?
    .iter()
    .map(|r| Ok((r.try_get(0)?, r.try_get(1)?)))
    .collect::<Result<_, sqlx::Error>>()?;
    let ids = cards
        .iter()
        .map(|(md, c)| {
            let id = made
                .get(*md)
                .with_context(|| format!("no record made for {md}'s card {}", c.key))?;
            Ok((*id, *c))
        })
        .collect::<Result<Vec<(i64, &NormalizedContact)>>>()?;
    let handles: Vec<(i64, &str)> = ids
        .iter()
        .flat_map(|(id, c)| {
            c.handles
                .iter()
                .filter_map(|h| h.handle.as_ref())
                .map(move |h| (*id, h.as_str()))
        })
        .collect();
    datalib_sql::values::fetch(
        conn,
        sql_id!("etl.render.grid.insert_contact_record_handles"),
        "INSERT OR IGNORE INTO contact_record_handles (record_id, handle)",
        2,
        "",
        &handles,
        |q, (id, handle)| q.bind(*id).bind(*handle),
    )
    .await
    .context("insert the records' handles")?;
    // A number a record writes without its country code makes no handle.
    let numbers: Vec<(i64, String)> = ids
        .iter()
        .flat_map(|(id, c)| {
            c.handles
                .iter()
                .filter_map(|h| Some((*id, h.home_digits()?)))
        })
        .collect();
    datalib_sql::values::fetch(
        conn,
        sql_id!("etl.render.grid.insert_record_numbers"),
        "INSERT OR IGNORE INTO contact_record_numbers (record_id, digits)",
        2,
        "",
        &numbers,
        |q, (id, digits)| q.bind(*id).bind(digits),
    )
    .await
    .context("insert the numbers without their country code")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid_index::source_cursor_tests::doc;
    use crate::grid_index::{apply_one, delete_documents, open_index, seal, WriteLock};
    use datalib_contact_schema::{ContactHandle, ContactKind};

    use datalib_sql::{test_sql, test_sql_id, Sql};
    fn riker(names: &[&str]) -> NormalizedContact {
        let mut c = NormalizedContact::new("src", "U_RIKER", ContactKind::Person);
        c.names = names.iter().map(|n| n.to_string()).collect();
        c.handles = vec![
            ContactHandle::email(None, "riker@enterprise.org"),
            ContactHandle::phone(None, "+1 202 555 0101"),
            ContactHandle::phone(None, "(907) 555-0142"),
        ];
        c
    }

    async fn count(pool: &sqlx::SqlitePool, table: &str) -> i64 {
        // Audited: `table` is a literal of this test.
        Sql::dynamic(test_sql_id!(), format!("SELECT count(*) FROM {table}"))
            .query_scalar()
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// (records, their handles, their numbers with no country code).
    async fn held(pool: &sqlx::SqlitePool) -> (i64, i64, i64) {
        (
            count(pool, "contact_records").await,
            count(pool, "contact_record_handles").await,
            count(pool, "contact_record_numbers").await,
        )
    }

    /// A document's card is one record naming the document, with its
    /// handles and numbers; a re-render replaces it, and it goes, with
    /// them, when its document does or stops being a card.
    #[tokio::test]
    async fn a_card_is_one_record_and_goes_with_its_document() {
        let td = tempfile::tempdir().unwrap();
        let pool = open_index(&td.path().join("db.sqlite")).await.unwrap();
        let lock = WriteLock::for_index(pool.clone());
        let card = |uuid: &str, contact: NormalizedContact| {
            let mut d = doc("src", uuid, "body");
            d.contact = Some(Box::new(contact));
            d
        };
        for md in [
            card("md-a", riker(&["Will Riker"])),
            card("md-b", riker(&["Number One"])),
        ] {
            apply_one(&lock, &md).await.unwrap();
        }
        seal(&lock).await.unwrap();
        assert_eq!(held(&pool).await, (2, 4, 2));

        apply_one(&lock, &card("md-b", riker(&["William"])))
            .await
            .unwrap();
        seal(&lock).await.unwrap();
        assert_eq!(held(&pool).await, (2, 4, 2), "a re-render replaces it");
        let names: Vec<(String, String)> =
            test_sql!("SELECT document_uuid, name FROM contact_records ORDER BY 1")
                .query_as()
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(
            names,
            [
                ("md-a".to_string(), "Will Riker".to_string()),
                ("md-b".to_string(), "William".to_string())
            ]
        );

        delete_documents(&lock, &["md-a".into()]).await.unwrap();
        seal(&lock).await.unwrap();
        assert_eq!(held(&pool).await, (1, 2, 1), "md-b's is left");

        apply_one(&lock, &doc("src", "md-b", "no longer a card"))
            .await
            .unwrap();
        seal(&lock).await.unwrap();
        assert_eq!(held(&pool).await, (0, 0, 0));
        pool.close().await;
    }
}
