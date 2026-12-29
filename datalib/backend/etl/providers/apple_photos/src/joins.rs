//! The two join tables a photo's albums and keywords are in. Core Data
//! puts its entity numbers in their names, and those differ between macOS
//! versions, so they are found by their shape.

use std::collections::BTreeMap;

use anyhow::{bail, Context, Result};
use datalib_etl::doltlite_raw::quote_ident;
use datalib_sql::{sql, sql_id, Sql};
use regex::Regex;
use sqlx::SqliteConnection;

/// `None` where the store holds no such table.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JoinTables {
    /// `Z_<n>KEYWORDS`: a photo's attributes row and a keyword.
    pub keywords: Option<Join>,
    /// `Z_<n>ASSETS`: a photo and an album.
    pub albums: Option<Join>,
}

/// A join table, its column naming the photo and its other one.
#[derive(Debug, Clone, PartialEq)]
pub struct Join {
    pub table: String,
    pub photo: String,
    pub other: String,
}

impl JoinTables {
    pub async fn of(conn: &mut SqliteConnection) -> Result<Self> {
        let rows: Vec<(String, String)> = sql!(
            "apple_photos.list_join_table_columns",
            "SELECT m.name, c.name FROM sqlite_master m, pragma_table_info(m.name) c \
              WHERE m.type = 'table' AND m.name GLOB 'Z_[0-9]*' ORDER BY m.name, c.cid"
        )
        .query_as()
        .fetch_all(conn)
        .await
        .context("list the library's join tables")?;
        let mut tables: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (table, column) in rows {
            tables.entry(table).or_default().push(column);
        }
        JoinTables::find(&tables)
    }

    fn find(tables: &BTreeMap<String, Vec<String>>) -> Result<Self> {
        Ok(JoinTables {
            keywords: one(tables, "KEYWORDS", "ASSETATTRIBUTES", "KEYWORDS")?,
            albums: one(tables, "ASSETS", "ASSETS", "ALBUMS")?,
        })
    }
}

/// The one table named `Z_<n><table>` with a `Z_<n><photo>` and a
/// `Z_<n><other>` column. A second is refused: the library is not shaped as
/// those this was written against.
fn one(
    tables: &BTreeMap<String, Vec<String>>,
    table: &str,
    photo: &str,
    other: &str,
) -> Result<Option<Join>> {
    let numbered = |entity: &str| Regex::new(&format!(r"^Z_\d+{entity}$"));
    let (name, photo, other) = (numbered(table)?, numbered(photo)?, numbered(other)?);
    let column = |columns: &[String], named: &Regex| {
        let mut found = columns.iter().filter(|c| named.is_match(c));
        found.next().filter(|_| found.next().is_none()).cloned()
    };
    let named = tables.iter().filter(|(t, _)| name.is_match(t));
    let mut joins: Vec<Join> = named
        .filter_map(|(table, columns)| {
            Some(Join {
                table: table.clone(),
                photo: column(columns, &photo)?,
                other: column(columns, &other)?,
            })
        })
        .collect();
    if joins.len() > 1 {
        let names: Vec<&str> = joins.iter().map(|j| j.table.as_str()).collect();
        bail!("more than one table looks like the join Z_<n>{table}: {names:?}");
    }
    Ok(joins.pop())
}

/// The index a photo's albums are found by: the table is keyed by the album
/// first. Made again each time the mirror fills the table.
pub async fn index_albums_by_photo(conn: &mut SqliteConnection) -> Result<()> {
    let Some(albums) = JoinTables::of(&mut *conn).await?.albums else {
        return Ok(());
    };
    // Audited: both names are the store's own, matched against
    // `Z_<digits><WORD>` and quoted.
    let create = format!(
        "CREATE INDEX IF NOT EXISTS album_join_by_asset ON {} ({})",
        quote_ident(&albums.table),
        quote_ident(&albums.photo),
    );
    Sql::dynamic(sql_id!("apple_photos.index_albums_by_photo"), create)
        .query()
        .execute(conn)
        .await
        .with_context(|| format!("index {}", albums.table))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(tables: &[(&str, &[&str])]) -> Result<JoinTables> {
        let columns = |c: &[&str]| c.iter().map(|c| c.to_string()).collect();
        let tables = tables.iter().map(|(n, c)| (n.to_string(), columns(c)));
        JoinTables::find(&tables.collect())
    }

    /// Whatever entity numbers this macOS gave them, and a table that only
    /// looks like one by name (`Z_32KEYASSETS`) is not taken.
    #[test]
    fn the_join_tables_are_found_by_shape() {
        let found = found(&[
            ("Z_1KEYWORDS", &["Z_1ASSETATTRIBUTES", "Z_52KEYWORDS"]),
            ("Z_33ASSETS", &["Z_33ALBUMS", "Z_3ASSETS", "Z_FOK_3ASSETS"]),
            ("Z_32KEYASSETS", &["Z_32ALBUMS", "Z_3KEYASSETS"]),
        ])
        .unwrap();
        let join = |table: &str, photo: &str, other: &str| {
            Some(Join {
                table: table.into(),
                photo: photo.into(),
                other: other.into(),
            })
        };
        assert_eq!(
            found.keywords,
            join("Z_1KEYWORDS", "Z_1ASSETATTRIBUTES", "Z_52KEYWORDS")
        );
        assert_eq!(found.albums, join("Z_33ASSETS", "Z_3ASSETS", "Z_33ALBUMS"));
    }

    #[test]
    fn two_candidates_for_one_join_are_refused() {
        let err = found(&[
            ("Z_33ASSETS", &["Z_33ALBUMS", "Z_3ASSETS"]),
            ("Z_34ASSETS", &["Z_34ALBUMS", "Z_3ASSETS"]),
        ])
        .unwrap_err();
        assert!(err.to_string().contains("more than one table"), "{err}");
    }
}
