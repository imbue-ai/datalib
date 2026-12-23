//! The tables this crate keeps, beside the documents where there are any:
//! the helper tables, what each unit read, which units are owed, and the
//! raw commit all of that is for. One transaction moves the commit and records what it owes, so a
//! run that stops leaves a store that says exactly what is left.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{bail, Context, Result};
use datalib_etl::doltlite_raw::quote_ident;
use datalib_etl_render::indexed_markdown::ORGANIZE_PREFIX;
use datalib_sql::{sql, sql_id, Sql};
use futures::TryStreamExt as _;
use sqlx::{Row as _, SqliteConnection, SqlitePool};

use crate::reader::{row_at, row_columns, Built, Read, WHOLE};
use crate::table::{Holds, Row, Table};
use crate::{Source, Units};
use datalib_schema::problems::ScopeKind;

/// Values bound in one JSON array.
const CHUNK: usize = 5_000;

const BOOKKEEPING: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS organize_raw_cursor (\
     id INTEGER PRIMARY KEY CHECK (id = 1), raw_commit TEXT NOT NULL, raw_tree TEXT NOT NULL)",
    // The shape each raw table had at the cursor.
    "CREATE TABLE IF NOT EXISTS organize_raw_shapes (tbl TEXT PRIMARY KEY NOT NULL, shape TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS organize_functions (\
     name TEXT PRIMARY KEY NOT NULL, position INTEGER NOT NULL, stamp TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS organize_owed (\
     fn TEXT NOT NULL, unit TEXT NOT NULL, PRIMARY KEY (fn, unit))",
    "CREATE TABLE IF NOT EXISTS organize_reads (\
     fn TEXT NOT NULL, unit TEXT NOT NULL, tbl TEXT NOT NULL, col TEXT NOT NULL, \
     value TEXT NOT NULL, PRIMARY KEY (fn, unit, tbl, col, value))",
    "CREATE INDEX IF NOT EXISTS organize_reads_by_row ON organize_reads (tbl, col, value)",
    "CREATE TABLE IF NOT EXISTS organize_failed (\
     fn TEXT NOT NULL, unit TEXT NOT NULL, error TEXT NOT NULL, PRIMARY KEY (fn, unit))",
    // What each unit found wrong with a raw row, as a `ProblemRow` in JSON.
    "CREATE TABLE IF NOT EXISTS organize_problems (\
     fn TEXT NOT NULL, unit TEXT NOT NULL, problem_uuid TEXT NOT NULL, \
     scope_key TEXT NOT NULL, problem TEXT NOT NULL, PRIMARY KEY (fn, unit, problem_uuid))",
    "CREATE INDEX IF NOT EXISTS organize_problems_by_scope ON organize_problems (scope_key)",
];

/// Every table `source` writes, besides the documents.
pub(crate) fn written(source: &Source) -> Vec<&'static Table> {
    let helpers = source.functions.iter().flat_map(|f| f.helpers());
    source.shared.iter().copied().chain(helpers).collect()
}

fn ddl_of(table: &Table) -> Vec<String> {
    let columns: String = table
        .columns
        .iter()
        .map(|c| {
            let kind = match c.holds {
                Holds::Integer => "INTEGER",
                Holds::Text | Holds::Json => "TEXT",
            };
            format!(", {} {kind}", quote_ident(c.name))
        })
        .collect();
    let index = |name: &str, on: &str| {
        format!(
            "CREATE INDEX IF NOT EXISTS {} ON {} ({on})",
            index_by(table, name),
            quote_ident(table.name)
        )
    };
    let mut out = vec![
        format!(
            "CREATE TABLE IF NOT EXISTS {} ({} TEXT PRIMARY KEY NOT NULL, \
             fn TEXT NOT NULL, unit TEXT NOT NULL{columns})",
            quote_ident(table.name),
            quote_ident(table.key)
        ),
        index("unit", "fn, unit"),
    ];
    let indexed = table.columns.iter().filter(|c| c.indexed);
    out.extend(indexed.map(|c| index(c.name, &quote_ident(c.name))));
    out
}

fn index_by(table: &Table, column: &str) -> String {
    quote_ident(&format!("{}_by_{column}", table.name))
}

/// Give the store this source's tables. They hold nothing that cannot be
/// worked out again, so any other set of them is dropped whole, and the
/// next run, finding no cursor, owes everything.
pub(crate) async fn make_tables(conn: &mut SqliteConnection, source: &Source) -> Result<()> {
    let tables = written(source).into_iter().flat_map(ddl_of);
    let wanted: Vec<String> = BOOKKEEPING
        .iter()
        .map(|s| s.to_string())
        .chain(tables)
        .collect();
    let wanted_text = wanted.join("\n");
    // Audited: one constant statement, and the DDL is built from `Table`
    // constants, quoted.
    let make = |ddl: &str| Sql::dynamic(sql_id!("etl.organize.make_table"), ddl);
    make("CREATE TABLE IF NOT EXISTS organize_shape (ddl TEXT PRIMARY KEY NOT NULL)")
        .query()
        .execute(&mut *conn)
        .await?;
    let held: Option<String> = sql!(
        "etl.organize.read_shape",
        "SELECT ddl FROM organize_shape LIMIT 1"
    )
    .query_scalar()
    .fetch_optional(&mut *conn)
    .await?;
    if held.as_ref() == Some(&wanted_text) {
        return Ok(());
    }
    let tables: Vec<String> = sql!(
        "etl.organize.list_tables",
        "SELECT name FROM sqlite_master WHERE type = 'table'"
    )
    .query_scalar()
    .fetch_all(&mut *conn)
    .await?;
    let shared: Vec<&str> = source.shared.iter().map(|t| t.name).collect();
    for table in tables {
        if table != "organize_shape"
            && (table.starts_with(ORGANIZE_PREFIX) || shared.contains(&table.as_str()))
        {
            // Audited: the name is quoted.
            Sql::dynamic(
                sql_id!("etl.organize.drop_table"),
                format!("DROP TABLE {}", quote_ident(&table)),
            )
            .query()
            .execute(&mut *conn)
            .await?;
        }
    }
    for ddl in &wanted {
        make(ddl).query().execute(&mut *conn).await?;
    }
    sql!("etl.organize.clear_shape", "DELETE FROM organize_shape")
        .query()
        .execute(&mut *conn)
        .await?;
    sql!(
        "etl.organize.write_shape",
        "INSERT INTO organize_shape (ddl) VALUES (?)"
    )
    .query()
    .bind(wanted_text)
    .execute(conn)
    .await?;
    Ok(())
}

/// Which units a change reaches: the ones it names, and the ones that
/// asked about a row like it.
pub(crate) struct Watch<'a> {
    source: &'a Source,
    /// (table, column) → the values rows had or have.
    touched: BTreeMap<(&'static str, &'static str), BTreeSet<String>>,
    /// (table, column) some unit has read by.
    read_by: Vec<(String, String)>,
    tables: Vec<&'static Table>,
}

impl<'a> Watch<'a> {
    pub async fn new(
        conn: &mut SqliteConnection,
        source: &'a Source,
        tables: Vec<&'static Table>,
    ) -> Result<Self> {
        let of = |t: &&'static Table| {
            let own = std::iter::once(t.key).chain(t.columns.iter().map(|c| c.name));
            own.map(|c| (t.name, c)).collect::<Vec<_>>()
        };
        let columns: Vec<_> = tables.iter().flat_map(of).collect();
        let read_by = sql!(
            "etl.organize.list_columns_read_by",
            "SELECT c.value ->> 0, c.value ->> 1 FROM json_each(?) c \
              WHERE EXISTS (SELECT 1 FROM organize_reads r INDEXED BY organize_reads_by_row \
                             WHERE r.tbl = c.value ->> 0 AND r.col = c.value ->> 1)"
        )
        .query_as()
        .bind(serde_json::to_string(&columns)?)
        .fetch_all(conn)
        .await?;
        Ok(Watch {
            source,
            touched: BTreeMap::new(),
            read_by,
            tables,
        })
    }

    /// The columns of `table` that can name a unit.
    fn columns(&self, table: &'static Table) -> BTreeSet<&'static str> {
        let units = self.source.functions.iter().flat_map(|f| f.units());
        let named = units.filter_map(|u| match u {
            Units::Rows(t) if t.name == table.name => Some(t.key),
            Units::Values(t, c) if t.name == table.name => Some(c),
            _ => None,
        });
        let own = std::iter::once(table.key).chain(table.columns.iter().map(|c| c.name));
        let read = own.filter(|c| {
            self.read_by
                .iter()
                .any(|(t, by)| t == table.name && by == c)
        });
        named.chain(read).collect()
    }

    /// A row was, or is now, `row`.
    pub fn saw(&mut self, row: &Row) {
        self.touched
            .entry((row.table.name, WHOLE))
            .or_default()
            .insert(String::new());
        for column in self.columns(row.table) {
            if let Some(value) = row.by(column) {
                self.touched
                    .entry((row.table.name, column))
                    .or_default()
                    .insert(value.to_string());
            }
        }
    }

    pub fn is_full(&self) -> bool {
        self.touched.values().map(BTreeSet::len).sum::<usize>() > CHUNK * 10
    }

    /// Owe every unit reached so far.
    pub async fn owe(&mut self, conn: &mut SqliteConnection) -> Result<()> {
        for ((name, column), values) in std::mem::take(&mut self.touched) {
            let table = self.tables.iter().find(|t| t.name == name);
            let table = table.context("a change to a table nobody declared")?;
            let values: Vec<String> = values.into_iter().collect();
            for chunk in values.chunks(CHUNK) {
                let bound = serde_json::to_string(chunk)?;
                for f in &self.source.functions {
                    let names_unit = f.units().iter().any(|u| match u {
                        Units::Rows(t) => t.name == name && column == table.key,
                        Units::Values(t, c) => t.name == name && *c == column,
                        Units::One(_) => false,
                    });
                    if names_unit {
                        sql!(
                            "etl.organize.owe_units_named",
                            "INSERT OR IGNORE INTO organize_owed (fn, unit) \
                             SELECT ?1, value FROM json_each(?2)"
                        )
                        .query()
                        .bind(f.name())
                        .bind(&bound)
                        .execute(&mut *conn)
                        .await?;
                    }
                }
                sql!(
                    "etl.organize.owe_units_that_read",
                    "INSERT OR IGNORE INTO organize_owed (fn, unit) \
                     SELECT fn, unit FROM organize_reads INDEXED BY organize_reads_by_row \
                      WHERE tbl = ?1 AND col = ?2 AND value IN (SELECT value FROM json_each(?3))"
                )
                .query()
                .bind(name)
                .bind(column)
                .bind(&bound)
                .execute(&mut *conn)
                .await?;
            }
        }
        Ok(())
    }
}

/// Every changed row of a raw table between two commits, both sides,
/// looking only at the columns the table declares.
pub(crate) async fn diff(
    raw: &SqlitePool,
    conn: &mut SqliteConnection,
    watch: &mut Watch<'_>,
    table: &'static Table,
    from: &str,
    to: &str,
) -> Result<usize> {
    let moved: Vec<String> = table
        .columns
        .iter()
        .map(|c| {
            format!(
                "{} IS NOT {}",
                quote_ident(&format!("from_{}", c.name)),
                quote_ident(&format!("to_{}", c.name))
            )
        })
        .collect();
    let moved = if moved.is_empty() {
        "0".to_string()
    } else {
        moved.join(" OR ")
    };
    // Only a column that can name a unit is needed, and a payload is large:
    // one is compared in the store and never sent.
    let small = |side: &str| {
        let mut out = vec![format!(
            "CAST({} AS TEXT)",
            quote_ident(&format!("{side}{}", table.key))
        )];
        out.extend(table.columns.iter().map(|c| match c.holds {
            Holds::Json => "NULL".to_string(),
            _ => format!(
                "CAST({} AS TEXT)",
                quote_ident(&format!("{side}{}", c.name))
            ),
        }));
        out.join(", ")
    };
    // Audited: every name is a `Table` constant's, quoted; both refs are bound.
    let sql = Sql::dynamic_on(
        sql_id!("etl.organize.list_changed_rows"),
        table.name,
        format!(
            "SELECT {}, {} FROM {} WHERE from_ref = ?1 AND to_ref = ?2 \
               AND diff_type != 'unchanged' AND (diff_type != 'modified' OR {moved})",
            small("from_"),
            small("to_"),
            quote_ident(&format!("dolt_diff_{}", table.name)),
        ),
    );
    let width = table.columns.len() + 1;
    let mut rows = sql.query().bind(from).bind(to).fetch(raw);
    let mut count = 0;
    while let Some(r) = rows
        .try_next()
        .await
        .with_context(|| format!("what changed in {} from {from} to {to}", table.name))?
    {
        count += 1;
        let sides = [row_at(table, &r, 0)?, row_at(table, &r, width)?];
        sides.iter().flatten().for_each(|row| watch.saw(row));
        if watch.is_full() {
            watch.owe(conn).await?;
        }
    }
    drop(rows);
    watch.owe(conn).await?;
    Ok(count)
}

/// Owe every unit `function` has written or read for, those `emitting`
/// what is held, and every one its sources name now.
pub(crate) async fn owe_everything(
    raw: &SqlitePool,
    conn: &mut SqliteConnection,
    source: &Source,
    function: &dyn crate::Organize,
    emitting: &[String],
) -> Result<()> {
    let name = function.name();
    owe(conn, name, emitting).await?;
    let ours = ["organize_reads", "organize_failed", "organize_problems"];
    // Those begin their primary key with the unit; the others have an index.
    let ours = ours.map(|t| (t, String::new()));
    let written = written(source);
    let rows = written
        .iter()
        .map(|t| (t.name, format!(" INDEXED BY {}", index_by(t, "unit"))));
    for (table, by) in rows.chain(ours) {
        // Audited: the table and its index are this store's own, quoted.
        Sql::dynamic_on(
            sql_id!("etl.organize.owe_units_stored"),
            table,
            format!(
                "INSERT OR IGNORE INTO organize_owed (fn, unit) \
                 SELECT DISTINCT fn, unit FROM {}{by} WHERE fn = ?",
                quote_ident(table)
            ),
        )
        .query()
        .bind(name)
        .execute(&mut *conn)
        .await?;
    }
    for units in function.units() {
        let (table, column) = match units {
            Units::One(unit) => {
                owe(conn, name, &[unit.to_string()]).await?;
                continue;
            }
            Units::Rows(t) => (t, t.key),
            Units::Values(t, c) => (t, c),
        };
        let own = written.iter().any(|t| t.name == table.name);
        let by = match own && column != table.key {
            true => format!(" INDEXED BY {}", index_by(table, column)),
            false => String::new(),
        };
        // Audited: every name is a `Table` constant's, quoted.
        let sql = Sql::dynamic_on(
            sql_id!("etl.organize.list_units_named"),
            table.name,
            format!(
                "SELECT DISTINCT CAST({0} AS TEXT) FROM {1}{by} WHERE {0} IS NOT NULL",
                quote_ident(column),
                quote_ident(table.name)
            ),
        );
        if own {
            let units: Vec<String> = sql.query_scalar().fetch_all(&mut *conn).await?;
            owe(conn, name, &units).await?;
            continue;
        }
        let mut found = sql.query_scalar::<String>().fetch(raw);
        let mut units = Vec::with_capacity(CHUNK);
        while let Some(unit) = found.try_next().await? {
            units.push(unit);
            if units.len() == CHUNK {
                owe(conn, name, &units).await?;
                units.clear();
            }
        }
        owe(conn, name, &units).await?;
    }
    Ok(())
}

pub(crate) async fn owe(
    conn: &mut SqliteConnection,
    function: &str,
    units: &[String],
) -> Result<()> {
    for chunk in units.chunks(CHUNK) {
        sql!(
            "etl.organize.owe_units",
            "INSERT OR IGNORE INTO organize_owed (fn, unit) SELECT ?1, value FROM json_each(?2)"
        )
        .query()
        .bind(function)
        .bind(serde_json::to_string(chunk)?)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// The `position` of a function the source no longer has, whose documents
/// are still to be removed.
pub(crate) const RETIRED: i64 = -1;

/// Take away the rows of a function the source no longer has. Its
/// documents stay until the run that replaces them has finished.
pub(crate) async fn forget(
    conn: &mut SqliteConnection,
    source: &Source,
    function: &str,
) -> Result<()> {
    let own = written(source).into_iter().map(|t| t.name);
    for table in own.chain([
        "organize_reads",
        "organize_failed",
        "organize_owed",
        "organize_problems",
    ]) {
        // Audited: the table is one of this store's own, quoted.
        Sql::dynamic_on(
            sql_id!("etl.organize.delete_retired_function"),
            table,
            format!("DELETE FROM {} WHERE fn = ?", quote_ident(table)),
        )
        .query()
        .bind(function)
        .execute(&mut *conn)
        .await?;
    }
    retire(conn, function).await
}

/// Note that what `function` emitted is to be swept.
pub(crate) async fn retire(conn: &mut SqliteConnection, function: &str) -> Result<()> {
    sql!(
        "etl.organize.retire_function",
        "INSERT OR REPLACE INTO organize_functions (name, position, stamp) VALUES (?, ?, '')"
    )
    .query()
    .bind(function)
    .bind(RETIRED)
    .execute(conn)
    .await?;
    Ok(())
}

/// What writing a batch did.
#[derive(Debug, Default, Clone)]
pub(crate) struct Wrote {
    pub rows_written: usize,
    pub rows_deleted: usize,
    pub failed: usize,
    /// The raw rows and units whose problems moved.
    pub problems_in: Vec<String>,
}

struct Held {
    row: Row,
    function: String,
    unit: String,
}

async fn held(
    conn: &mut SqliteConnection,
    table: &'static Table,
    which: &str,
    function: Option<&str>,
    values: &[&str],
) -> Result<Vec<Held>> {
    let mut out = Vec::new();
    for chunk in values.chunks(CHUNK) {
        // Audited: `which` is one of two conditions written in this file,
        // and every name is a `Table` constant's, quoted.
        let sql = Sql::dynamic_on(
            sql_id!("etl.organize.read_rows_held"),
            table.name,
            format!(
                "SELECT fn, unit, {} FROM {} {which}",
                row_columns(table, ""),
                quote_ident(table.name)
            ),
        );
        let mut query = sql.query().bind(serde_json::to_string(chunk)?);
        if let Some(function) = function {
            query = query.bind(function);
        }
        for r in query.fetch_all(&mut *conn).await? {
            if let Some(row) = row_at(table, &r, 2)? {
                out.push(Held {
                    row,
                    function: r.try_get(0)?,
                    unit: r.try_get(1)?,
                });
            }
        }
    }
    Ok(out)
}

/// Replace all that `built`'s units own by what they came to, record what
/// they read, and owe whoever read a row that moved. A unit that failed
/// keeps the rows it had, and is owed again only when something it read
/// changes: it is a pure function, so asking again would fail again.
pub(crate) async fn write(
    conn: &mut SqliteConnection,
    source: &Source,
    function: &dyn crate::Organize,
    built: &[Built],
) -> Result<Wrote> {
    let name = function.name();
    let mut wrote = Wrote::default();
    let mut new: HashMap<&'static str, BTreeMap<String, (String, Row)>> = HashMap::new();
    let mut done: Vec<&str> = Vec::new();
    let mut failed: Vec<(&str, String)> = Vec::new();
    let mut reads: BTreeSet<(&str, &Read)> = BTreeSet::new();
    let may_write: Vec<&'static Table> = source
        .shared
        .iter()
        .copied()
        .chain(function.helpers())
        .collect();
    for b in built {
        reads.extend(b.reads.iter().map(|r| (b.unit.as_str(), r)));
        let rows = match &b.outcome {
            Ok(output) => &output.rows,
            Err(e) => {
                failed.push((&b.unit, format!("{e:#}")));
                continue;
            }
        };
        done.push(&b.unit);
        for row in rows {
            let table = row.table.name;
            if !may_write.iter().any(|t| t.name == table) {
                bail!("{name} writes {table}, which it does not declare");
            }
            let was = new
                .entry(table)
                .or_default()
                .insert(row.key.clone(), (b.unit.clone(), row.clone()));
            if let Some((other, _)) = was {
                two_owners(table, &row.key, (name, &other), (name, &b.unit))?;
            }
        }
    }
    let mut watch = Watch::new(conn, source, written(source)).await?;
    for table in &may_write {
        let now = new.remove(table.name).unwrap_or_default();
        let had = held(
            conn,
            table,
            &format!(
                "INDEXED BY {} WHERE unit IN (SELECT value FROM json_each(?1)) AND fn = ?2",
                index_by(table, "unit")
            ),
            Some(name),
            &done,
        )
        .await?;
        let mut had: HashMap<String, Held> =
            had.into_iter().map(|h| (h.row.key.clone(), h)).collect();
        let unseen: Vec<&str> = now
            .keys()
            .filter(|k| !had.contains_key(*k))
            .map(String::as_str)
            .collect();
        let key = format!(
            "WHERE {} IN (SELECT value FROM json_each(?1))",
            quote_ident(table.key)
        );
        for other in held(conn, table, &key, None, &unseen).await? {
            // Its owner is still to be built, or gave no answer: it does
            // not hold on to the row.
            if !lets_go(conn, &other).await? {
                let unit = &now[&other.row.key].0;
                two_owners(
                    table.name,
                    &other.row.key,
                    (&other.function, &other.unit),
                    (name, unit),
                )?;
            }
            had.insert(other.row.key.clone(), other);
        }
        let mut deletes = Vec::new();
        let mut upserts = Vec::new();
        for (key, h) in &had {
            if !now.contains_key(key) {
                watch.saw(&h.row);
                deletes.push(key.as_str());
            }
        }
        for (key, (unit, row)) in &now {
            let was = had.get(key);
            let same = was.is_some_and(|h| h.row.values == row.values);
            if !same {
                was.into_iter().for_each(|h| watch.saw(&h.row));
                watch.saw(row);
            }
            if !same || was.is_some_and(|h| h.unit != *unit || h.function != name) {
                upserts.push((unit.as_str(), row));
            }
        }
        wrote.rows_deleted += deletes.len();
        wrote.rows_written += upserts.len();
        delete_keys(conn, table, &deletes).await?;
        upsert(conn, table, name, &upserts).await?;
    }
    watch.owe(conn).await?;

    let units: Vec<&str> = built.iter().map(|b| b.unit.as_str()).collect();
    write_reads(conn, name, &units, &reads).await?;
    let bound = serde_json::to_string(&units)?;
    wrote.problems_in = write_problems(conn, name, built, &bound).await?;
    for table in ["organize_owed", "organize_failed"] {
        // Audited: one of two names written here.
        Sql::dynamic_on(
            sql_id!("etl.organize.clear_units"),
            table,
            format!(
                "DELETE FROM {table} WHERE fn = ? AND unit IN (SELECT value FROM json_each(?))"
            ),
        )
        .query()
        .bind(name)
        .bind(&bound)
        .execute(&mut *conn)
        .await?;
    }
    wrote.failed = failed.len();
    sql!(
        "etl.organize.insert_failed_units",
        "INSERT INTO organize_failed (fn, unit, error) \
         SELECT ?1, value ->> 0, value ->> 1 FROM json_each(?2)"
    )
    .query()
    .bind(name)
    .bind(serde_json::to_string(&failed)?)
    .execute(conn)
    .await?;
    Ok(wrote)
}

fn two_owners(table: &str, key: &str, a: (&str, &str), b: (&str, &str)) -> Result<()> {
    bail!(
        "two units write {key} of {table}: {} {:?} and {} {:?}",
        a.0,
        a.1,
        b.0,
        b.1
    )
}

async fn lets_go(conn: &mut SqliteConnection, held: &Held) -> Result<bool> {
    Ok(sql!(
        "etl.organize.check_owner_lets_go",
        "SELECT EXISTS (SELECT 1 FROM organize_owed WHERE fn = ?1 AND unit = ?2) \
             OR EXISTS (SELECT 1 FROM organize_failed WHERE fn = ?1 AND unit = ?2)"
    )
    .query_scalar()
    .bind(&held.function)
    .bind(&held.unit)
    .fetch_one(conn)
    .await?)
}

async fn delete_keys(
    conn: &mut SqliteConnection,
    table: &'static Table,
    keys: &[&str],
) -> Result<()> {
    for chunk in keys.chunks(CHUNK) {
        // Audited: every name is a `Table` constant's, quoted.
        Sql::dynamic_on(
            sql_id!("etl.organize.delete_rows"),
            table.name,
            format!(
                "DELETE FROM {} WHERE {} IN (SELECT value FROM json_each(?))",
                quote_ident(table.name),
                quote_ident(table.key)
            ),
        )
        .query()
        .bind(serde_json::to_string(chunk)?)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

async fn upsert(
    conn: &mut SqliteConnection,
    table: &'static Table,
    function: &str,
    rows: &[(&str, &Row)],
) -> Result<()> {
    let names: String = table
        .columns
        .iter()
        .map(|c| format!(", {}", quote_ident(c.name)))
        .collect();
    let values: String = (0..table.columns.len())
        .map(|i| format!(", value ->> {}", i + 2))
        .collect();
    // Audited: every name is a `Table` constant's, quoted.
    let sql = Sql::dynamic_on(
        sql_id!("etl.organize.upsert_rows"),
        table.name,
        format!(
            "INSERT OR REPLACE INTO {} ({}, fn, unit{names}) \
             SELECT value ->> 0, ?2, value ->> 1{values} FROM json_each(?1)",
            quote_ident(table.name),
            quote_ident(table.key)
        ),
    );
    for chunk in rows.chunks(CHUNK) {
        let bound: Vec<Vec<Option<&str>>> = chunk
            .iter()
            .map(|(unit, row)| {
                [Some(row.key.as_str()), Some(unit)]
                    .into_iter()
                    .chain(row.values.iter().map(Option::as_deref))
                    .collect()
            })
            .collect();
        sql.query()
            .bind(serde_json::to_string(&bound)?)
            .bind(function)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// Replace what `built`'s units found wrong, `units` being their names
/// bound; the scopes in which that changed anything.
async fn write_problems(
    conn: &mut SqliteConnection,
    function: &str,
    built: &[Built],
    units: &str,
) -> Result<Vec<String>> {
    type Found = (String, String, String, String);
    let had: BTreeSet<Found> = sql!(
        "etl.organize.read_units_problems",
        "SELECT unit, problem_uuid, scope_key, problem FROM organize_problems \
          WHERE fn = ?1 AND unit IN (SELECT value FROM json_each(?2))"
    )
    .query_as()
    .bind(function)
    .bind(units)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .collect();
    let mut now: BTreeSet<Found> = BTreeSet::new();
    for (b, p) in built
        .iter()
        .flat_map(|b| b.problems.iter().map(move |p| (b, p)))
    {
        // A document's own problems are its document's to carry.
        anyhow::ensure!(
            p.scope_kind == ScopeKind::Entity,
            "{function} {:?} reported a problem on document {}",
            b.unit,
            p.scope_key
        );
        let as_json = serde_json::to_string(p)?;
        let (id, scope) = (p.problem_uuid.clone(), p.scope_key.clone());
        now.insert((b.unit.clone(), id, scope, as_json));
    }
    if had == now {
        return Ok(Vec::new());
    }
    sql!(
        "etl.organize.delete_units_problems",
        "DELETE FROM organize_problems \
          WHERE fn = ?1 AND unit IN (SELECT value FROM json_each(?2))"
    )
    .query()
    .bind(function)
    .bind(units)
    .execute(&mut *conn)
    .await?;
    sql!(
        "etl.organize.insert_units_problems",
        "INSERT OR REPLACE INTO organize_problems (fn, unit, problem_uuid, scope_key, problem) \
         SELECT ?1, value ->> 0, value ->> 1, value ->> 2, value ->> 3 FROM json_each(?2)"
    )
    .query()
    .bind(function)
    .bind(serde_json::to_string(&now)?)
    .execute(conn)
    .await?;
    let moved = had.symmetric_difference(&now).map(|f| f.2.clone());
    Ok(moved.collect::<BTreeSet<_>>().into_iter().collect())
}

/// Owe each unit recorded to have asked about any of `values`, of `kind`:
/// a `(table, column)` that stands for something no raw row is.
pub(crate) async fn owe_askers(
    conn: &mut SqliteConnection,
    kind: (&str, &str),
    values: &[String],
) -> Result<()> {
    sql!(
        "etl.organize.owe_units_that_asked",
        "INSERT OR IGNORE INTO organize_owed (fn, unit) \
         SELECT fn, unit FROM organize_reads INDEXED BY organize_reads_by_row \
          WHERE tbl = ?1 AND col = ?2 AND value IN (SELECT value FROM json_each(?3))"
    )
    .query()
    .bind(kind.0)
    .bind(kind.1)
    .bind(serde_json::to_string(values)?)
    .execute(conn)
    .await?;
    Ok(())
}

/// Every value of `kind` ([`owe_askers`]) some unit asked about.
pub(crate) async fn asked_about(
    conn: &mut SqliteConnection,
    kind: (&str, &str),
) -> Result<Vec<String>> {
    Ok(sql!(
        "etl.organize.list_values_asked_about",
        "SELECT DISTINCT value FROM organize_reads INDEXED BY organize_reads_by_row \
          WHERE tbl = ? AND col = ?"
    )
    .query_scalar()
    .bind(kind.0)
    .bind(kind.1)
    .fetch_all(conn)
    .await?)
}

/// Every problem some unit finds in one of `scopes`, or in any.
pub(crate) async fn problems_in(
    conn: &mut SqliteConnection,
    scopes: Option<&[String]>,
) -> Result<Vec<datalib_schema::problems::ProblemRow>> {
    let found: Vec<String> = match scopes {
        Some(scopes) => {
            sql!(
                "etl.organize.read_problems_in",
                "SELECT problem FROM organize_problems INDEXED BY organize_problems_by_scope \
                  WHERE scope_key IN (SELECT value FROM json_each(?)) ORDER BY problem_uuid"
            )
            .query_scalar()
            .bind(serde_json::to_string(scopes)?)
            .fetch_all(conn)
            .await?
        }
        None => {
            sql!(
                "etl.organize.read_every_problem",
                "SELECT problem FROM organize_problems ORDER BY problem_uuid"
            )
            .query_scalar()
            .fetch_all(conn)
            .await?
        }
    };
    // Two units may each have found one.
    let mut out: BTreeMap<String, datalib_schema::problems::ProblemRow> = BTreeMap::new();
    for text in found {
        let row: datalib_schema::problems::ProblemRow = serde_json::from_str(&text)?;
        out.insert(row.problem_uuid.clone(), row);
    }
    Ok(out.into_values().collect())
}

async fn write_reads(
    conn: &mut SqliteConnection,
    function: &str,
    units: &[&str],
    reads: &BTreeSet<(&str, &Read)>,
) -> Result<()> {
    let had: HashSet<(String, String, String, String)> = sql!(
        "etl.organize.read_units_reads",
        "SELECT unit, tbl, col, value FROM organize_reads \
          WHERE fn = ?1 AND unit IN (SELECT value FROM json_each(?2))"
    )
    .query_as()
    .bind(function)
    .bind(serde_json::to_string(units)?)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .collect();
    let now: HashSet<(String, String, String, String)> = reads
        .iter()
        .map(|(unit, r)| {
            (
                unit.to_string(),
                r.table.to_string(),
                r.column.to_string(),
                r.value.clone(),
            )
        })
        .collect();
    let gone: Vec<_> = had.difference(&now).collect();
    let mut added: Vec<_> = now.difference(&had).collect();
    added.sort();
    for chunk in gone.chunks(CHUNK) {
        sql!(
            "etl.organize.delete_reads",
            "DELETE FROM organize_reads WHERE (fn, unit, tbl, col, value) IN (\
             SELECT ?1, value ->> 0, value ->> 1, value ->> 2, value ->> 3 FROM json_each(?2))"
        )
        .query()
        .bind(function)
        .bind(serde_json::to_string(chunk)?)
        .execute(&mut *conn)
        .await?;
    }
    for chunk in added.chunks(CHUNK) {
        sql!(
            "etl.organize.insert_reads",
            "INSERT INTO organize_reads (fn, unit, tbl, col, value) \
             SELECT ?1, value ->> 0, value ->> 1, value ->> 2, value ->> 3 FROM json_each(?2)"
        )
        .query()
        .bind(function)
        .bind(serde_json::to_string(chunk)?)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}
