//! The tables this crate keeps beside the nodes: the helper tables, who
//! emitted each node, what each unit read, which units are owed, and the
//! raw commit all of that is for. One transaction moves the commit and records what it owes, so a
//! run that stops leaves a store that says exactly what is left.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use anyhow::{ensure, Context, Result};
use datalib_etl::doltlite_raw::quote_ident;
use datalib_etl_render::indexed_markdown::ORGANIZE_PREFIX;
use datalib_schema::organize_tables;
use datalib_schema::problems::one_per_id;
use datalib_sql::{sql, sql_id, Sql};
use futures::TryStreamExt as _;
use sqlx::sqlite::SqliteRow;
use sqlx::{SqliteConnection, SqlitePool};

use crate::reader::{
    each_row, index_clause, order_of_units, row_at, row_columns, Built, Read, WHOLE,
};
use crate::table::{Column, Holds, Lacks, Row, Table};
use crate::{Function, Source, Units};

/// Values bound in one JSON array.
const CHUNK: usize = 5_000;

/// Every table `source` writes, besides the nodes.
pub(crate) fn written(source: &dyn Source) -> Vec<&'static Table> {
    source.functions().iter().filter_map(|f| f.writes).collect()
}

/// How every table this crate keeps in `source`'s store is declared.
fn declared(source: &dyn Source) -> Vec<String> {
    let bookkeeping = organize_tables::ddl().map(str::to_string);
    let helpers = written(source).into_iter().flat_map(ddl_of);
    bookkeeping.chain(helpers).collect()
}

/// A hash of how `source`'s store is declared. One made to any other holds
/// nothing this build reads, and all of it is built again.
pub fn shape_hash(source: &dyn Source) -> String {
    datalib_store_meta::schema_hash(declared(source).iter().map(String::as_str))
}

fn ddl_of(table: &Table) -> Vec<String> {
    let columns: String = table
        .columns
        .iter()
        .map(|c| format!(", {} TEXT", quote_ident(c.name)))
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
             unit TEXT NOT NULL{columns})",
            quote_ident(table.name),
            quote_ident(table.key)
        ),
        index("unit", "unit"),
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
pub(crate) async fn make_tables(conn: &mut SqliteConnection, source: &dyn Source) -> Result<()> {
    let wanted = declared(source);
    let wanted_text = wanted.join("\n");
    // Audited: one constant statement, and the DDL is built from `Table`
    // constants, quoted.
    let make = |ddl: &str| Sql::dynamic(sql_id!("etl.organize.make_table"), ddl);
    let [(_, shape)] = organize_tables::shape::DDL else {
        unreachable!("a struct declares one table")
    };
    make(shape).query().execute(&mut *conn).await?;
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
    for table in tables {
        if table != "organize_shape" && table.starts_with(ORGANIZE_PREFIX) {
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
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Make `organize_functions` hold `source`'s functions; true where it held
/// any other, and then nothing the store holds is to be relied on. So this
/// is written in the transaction that owes everything again.
pub(crate) async fn write_functions(
    conn: &mut SqliteConnection,
    source: &dyn Source,
) -> Result<bool> {
    type Declared = (String, String, String, i64, Option<String>);
    let mut now: BTreeSet<Declared> = BTreeSet::new();
    for (position, f) in source.functions().iter().enumerate() {
        for units in f.units() {
            let (table, column) = match units {
                Units::Rows(t) => (t.name, t.key),
                Units::Values(t, column) => (t.name, column),
                Units::One(unit) => ("", unit),
            };
            now.insert((
                f.name.to_string(),
                table.to_string(),
                column.to_string(),
                position as i64,
                f.writes.map(|t| t.name.to_string()),
            ));
        }
    }
    let had: Vec<Declared> = sql!(
        "etl.organize.read_functions",
        "SELECT function, table_name, column_name, position, writes FROM organize_functions"
    )
    .query_as()
    .fetch_all(&mut *conn)
    .await?;
    if had.into_iter().collect::<BTreeSet<_>>() == now {
        return Ok(false);
    }
    sql!(
        "etl.organize.clear_functions",
        "DELETE FROM organize_functions"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    sql!(
        "etl.organize.write_functions",
        "INSERT INTO organize_functions (function, table_name, column_name, position, writes) \
         SELECT value ->> 0, value ->> 1, value ->> 2, value ->> 3, value ->> 4 FROM json_each(?)"
    )
    .query()
    .bind(serde_json::to_string(&now)?)
    .execute(conn)
    .await?;
    Ok(true)
}

/// Which units a change reaches: the ones it names, and the ones that
/// asked about a row like it.
pub(crate) struct Watch<'a> {
    source: &'a dyn Source,
    /// (table, column) → the values rows had or have.
    touched: BTreeMap<(&'static str, &'static str), BTreeSet<String>>,
    /// (table, column) some unit has read by.
    read_by: Vec<(String, String)>,
}

impl<'a> Watch<'a> {
    pub async fn new(
        conn: &mut SqliteConnection,
        source: &'a dyn Source,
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
                             WHERE r.table_name = c.value ->> 0 AND r.column_name = c.value ->> 1)"
        )
        .query_as()
        .bind(serde_json::to_string(&columns)?)
        .fetch_all(conn)
        .await?;
        Ok(Watch {
            source,
            touched: BTreeMap::new(),
            read_by,
        })
    }

    /// The columns of `table` that can name a unit.
    fn columns(&self, table: &'static Table) -> BTreeSet<&'static str> {
        let units = self.source.functions().iter().flat_map(|f| f.units());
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
            let values: Vec<String> = values.into_iter().collect();
            for chunk in values.chunks(CHUNK) {
                let bound = serde_json::to_string(chunk)?;
                for f in self.source.functions() {
                    if f.is_named_by(name, column) {
                        owe(conn, f.name, chunk).await?;
                    }
                }
                sql!(
                    "etl.organize.owe_units_that_read",
                    "INSERT OR IGNORE INTO organize_owed (function, unit) \
                     SELECT function, unit FROM organize_reads INDEXED BY organize_reads_by_row \
                      WHERE table_name = ?1 AND column_name = ?2 AND value IN (SELECT value FROM json_each(?3))"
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

/// Lists the rows of a raw table that differ between two commits, given as
/// `?1` and `?2`, looking only at the columns the table declares: each as it
/// was, then as it is.
fn list_changed(table: &'static Table, lacks: &Lacks) -> Sql {
    let held = |c: &&Column| !lacks.column(table.name, c.name);
    // The column its rows are found by may not be the raw table's own key, so
    // it can change in a row that stays.
    let columns = table.columns.iter().filter(held).map(|c| c.name);
    let moved: Vec<String> = std::iter::once(table.key)
        .chain(columns)
        .map(|c| {
            let (from, to) = (table.sql(c, "from_"), table.sql(c, "to_"));
            format!("{from} IS NOT {to}")
        })
        .collect();
    let moved = moved.join(" OR ");
    // Only a column that can name a unit is needed, and a payload is large:
    // one is compared in the store and never sent.
    let small = |side: &str| {
        let mut out = vec![format!(
            "CAST({} AS TEXT)",
            quote_ident(&format!("{side}{}", table.key))
        )];
        out.extend(table.columns.iter().map(|c| match c.holds {
            _ if !held(&c) => "NULL".to_string(),
            Holds::Json | Holds::Blob => "NULL".to_string(),
            Holds::Text | Holds::Value(..) => {
                format!("CAST({} AS TEXT)", table.sql(c.name, side))
            }
        }));
        out.join(", ")
    };
    // Audited: every name is a `Table` constant's, quoted; both refs are bound.
    Sql::dynamic_on(
        sql_id!("etl.organize.list_changed_rows"),
        table.name,
        format!(
            "SELECT {}, {} FROM {} WHERE from_ref = ?1 AND to_ref = ?2 \
               AND diff_type != 'unchanged' AND (diff_type != 'modified' OR {moved})",
            small("from_"),
            small("to_"),
            quote_ident(&format!("dolt_diff_{}", table.name)),
        ),
    )
}

/// What [`list_changed`] gives of one row.
fn sides(table: &'static Table, r: &SqliteRow) -> Result<[Option<Row>; 2]> {
    Ok([
        row_at(table, r, 0)?,
        row_at(table, r, table.columns.len() + 1)?,
    ])
}

/// Every row of `table` in the raw store `raw` that differs between two
/// commits, as it was and as it is: for whoever follows one outside a run.
pub async fn changed_rows(
    raw: &SqlitePool,
    table: &'static Table,
    (from, to): (&str, &str),
) -> Result<Vec<Row>> {
    let sql = list_changed(table, &Lacks::default());
    let mut rows = sql.query().bind(from).bind(to).fetch(raw);
    let mut out = Vec::new();
    while let Some(r) = rows.try_next().await? {
        out.extend(sides(table, &r)?.into_iter().flatten());
    }
    Ok(out)
}

/// Owe what the rows of a raw table that differ between two commits reach.
pub(crate) async fn diff(
    raw: &SqlitePool,
    conn: &mut SqliteConnection,
    watch: &mut Watch<'_>,
    table: &'static Table,
    lacks: &Lacks,
    (from, to): (&str, &str),
) -> Result<usize> {
    let sql = list_changed(table, lacks);
    let mut rows = sql.query().bind(from).bind(to).fetch(raw);
    let mut count = 0;
    while let Some(r) = rows
        .try_next()
        .await
        .with_context(|| format!("what changed in {} from {from} to {to}", table.name))?
    {
        count += 1;
        let sides = sides(table, &r)?;
        sides.iter().flatten().for_each(|row| watch.saw(row));
        if watch.is_full() {
            watch.owe(conn).await?;
        }
    }
    drop(rows);
    watch.owe(conn).await?;
    Ok(count)
}

/// Owe every unit the sources of `function` name now, those of a raw table
/// in the order it is stored, then each it has written, emitted or read for.
pub(crate) async fn owe_everything(
    raw: &SqlitePool,
    conn: &mut SqliteConnection,
    source: &dyn Source,
    held: &[&'static Table],
    lacks: &Lacks,
    function: &Function,
) -> Result<()> {
    let name = function.name;
    let written = written(source);
    let own_units = function.writes.map(|t| (t, "unit"));
    let mut named_by: Vec<(&'static Table, &'static str)> = own_units.into_iter().collect();
    for units in function.units() {
        match units {
            Units::One(unit) => owe(conn, name, &[unit.to_string()]).await?,
            Units::Rows(t) => named_by.push((t, t.key)),
            Units::Values(t, c) => named_by.push((t, c)),
        }
    }
    for (table, column) in named_by {
        let own = written.iter().any(|t| t.name == table.name);
        let there = held.iter().any(|t| t.name == table.name);
        if !own && (!there || lacks.column(table.name, column)) {
            continue;
        }
        let by = match table.value(column) {
            Some((_, Some(index))) => format!("INDEXED BY {}", quote_ident(index)),
            _ if own && column != table.key => {
                format!("INDEXED BY {}", index_by(table, column))
            }
            _ => String::new(),
        };
        let list = |select: &str, by: &str, order: &str| {
            // Audited: every name is a `Table` constant's or a key column's,
            // quoted.
            Sql::dynamic_on(
                sql_id!("etl.organize.list_units_named"),
                table.name,
                format!(
                    "{select} CAST({0} AS TEXT) FROM {1} {by} WHERE {0} IS NOT NULL{order}",
                    table.sql(column, ""),
                    quote_ident(table.name)
                ),
            )
        };
        if own {
            let sql = list("SELECT DISTINCT", &by, "");
            let units: Vec<String> = sql.query_scalar().fetch_all(&mut *conn).await?;
            owe(conn, name, &units).await?;
            continue;
        }
        let sql = match column == table.key {
            true => {
                let mut raw = raw.acquire().await?;
                let by = index_clause(&mut raw, table, column).await?;
                match order_of_units(&mut raw, table).await? {
                    Some(order) => list("SELECT", &by, &format!(" ORDER BY {order}")),
                    None => list("SELECT DISTINCT", &by, ""),
                }
            }
            false => list("SELECT DISTINCT", &by, ""),
        };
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
    sql!(
        "etl.organize.owe_units_recorded",
        "INSERT OR IGNORE INTO organize_owed (function, unit) \
         SELECT function, unit FROM organize_nodes INDEXED BY organize_nodes_by_unit WHERE function = ?1 \
         UNION SELECT function, unit FROM organize_reads WHERE function = ?1 \
         UNION SELECT function, unit FROM organize_problems WHERE function = ?1"
    )
    .query()
    .bind(name)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The columns `table` is stored in the order of.
pub(crate) async fn key_of(conn: &mut SqliteConnection, table: &str) -> Result<String> {
    let columns: Vec<String> = sql!(
        "etl.organize.list_key_columns",
        "SELECT name FROM pragma_table_info(?) WHERE pk > 0 ORDER BY pk"
    )
    .query_scalar()
    .bind(table)
    .fetch_all(conn)
    .await?;
    if columns.is_empty() {
        return Ok("rowid".to_string());
    }
    let columns: Vec<String> = columns.iter().map(|c| quote_ident(c)).collect();
    Ok(columns.join(", "))
}

pub(crate) async fn owe(
    conn: &mut SqliteConnection,
    function: &str,
    units: &[String],
) -> Result<()> {
    for chunk in units.chunks(CHUNK) {
        sql!(
            "etl.organize.owe_units",
            "INSERT OR IGNORE INTO organize_owed (function, unit) SELECT ?1, value FROM json_each(?2)"
        )
        .query()
        .bind(function)
        .bind(serde_json::to_string(chunk)?)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Owed under this name while the store may hold what none of the source's
/// functions emits.
pub(crate) const SWEEP: &str = "";

/// Take away what is recorded of any function but `functions`. Its nodes
/// stay, no one's, until the run that replaces them has finished.
pub(crate) async fn forget_all_but(
    conn: &mut SqliteConnection,
    functions: &[Function],
) -> Result<()> {
    let names: Vec<&str> = functions.iter().map(|f| f.name).collect();
    let names = serde_json::to_string(&names)?;
    for table in [
        "organize_nodes",
        "organize_reads",
        "organize_owed",
        "organize_problems",
    ] {
        // Audited: one of the names written here.
        Sql::dynamic_on(
            sql_id!("etl.organize.delete_other_functions"),
            table,
            format!("DELETE FROM {table} WHERE function NOT IN (SELECT value FROM json_each(?))"),
        )
        .query()
        .bind(&names)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// What writing a batch did.
#[derive(Debug, Default, Clone)]
pub(crate) struct Wrote {
    pub rows_written: usize,
    pub rows_deleted: usize,
    pub failed: usize,
    /// The documents, raw rows and units these units have or had a problem
    /// with.
    pub problems_in: BTreeSet<String>,
}

/// The rows of `table` that `units` wrote, by key.
async fn held(
    conn: &mut SqliteConnection,
    table: &'static Table,
    units: &str,
) -> Result<BTreeMap<String, Row>> {
    // Audited: every name is a `Table` constant's, quoted.
    let sql = Sql::dynamic_on(
        sql_id!("etl.organize.read_rows_held"),
        table.name,
        format!(
            "SELECT {} FROM {} INDEXED BY {} WHERE unit IN (SELECT value FROM json_each(?))",
            row_columns(table, "", &Lacks::default()),
            quote_ident(table.name),
            index_by(table, "unit")
        ),
    );
    let mut held = BTreeMap::new();
    each_row(table, sql.query().bind(units).fetch(conn), |row| {
        held.insert(row.key().to_string(), row);
    })
    .await?;
    Ok(held)
}

/// Replace all that `built`'s units own by what they came to, record what
/// they read, and owe whoever read a row that moved. A unit that failed
/// keeps the rows it had, and is owed again only when something it read
/// changes: it is a pure function, so asking again would fail again. They
/// are all that `name` is owed from `first` to `last`: what is owed anew is
/// put after everything there is.
pub(crate) async fn write(
    conn: &mut SqliteConnection,
    source: &dyn Source,
    function: &Function,
    built: &[Built],
    (first, last): (i64, i64),
) -> Result<Wrote> {
    let name = function.name;
    let mut wrote = Wrote::default();
    let done: Vec<&Built> = built.iter().filter(|b| b.outcome.is_ok()).collect();
    wrote.failed = built.len() - done.len();
    let mut now: BTreeMap<&str, (&str, &Row)> = BTreeMap::new();
    for b in &done {
        for row in b.outcome.iter().flat_map(|o| &o.rows) {
            let table = row.table.name;
            ensure!(
                function.writes_to(table),
                "{name} writes {table}, which it does not declare"
            );
            // So no two units can write one row.
            ensure!(
                row.key().starts_with(&b.unit),
                "{name} {:?} writes {:?} of {table}: a row's key starts with its unit",
                b.unit,
                row.key()
            );
            let twice = now.insert(row.key(), (&b.unit, row));
            ensure!(
                twice.is_none(),
                "{name} writes {} of {table} twice",
                row.key()
            );
        }
    }
    if let Some(table) = function.writes {
        let done: Vec<&str> = done.iter().map(|b| b.unit.as_str()).collect();
        let had = held(conn, table, &serde_json::to_string(&done)?).await?;
        let mut watch = Watch::new(conn, source, written(source)).await?;
        let same = |key: &str| {
            let now = now.get(key).map(|(_, row)| &row.held.values);
            now.is_some() && now == had.get(key).map(|row| &row.held.values)
        };
        let gone: Vec<&Row> = had.values().filter(|r| !same(r.key())).collect();
        let new: Vec<(&str, &Row)> = now.values().copied().collect();
        let new: Vec<_> = new.into_iter().filter(|(_, r)| !same(r.key())).collect();
        gone.iter().for_each(|row| watch.saw(row));
        new.iter().for_each(|(_, row)| watch.saw(row));
        delete(conn, table, &gone).await?;
        insert(conn, table, &new).await?;
        wrote.rows_deleted = gone.len();
        wrote.rows_written = new.len();
        watch.owe(conn).await?;
    }

    let units: Vec<&str> = built.iter().map(|b| b.unit.as_str()).collect();
    let reads = built.iter();
    let reads = reads.flat_map(|b| b.reads.iter().map(|r| (b.unit.as_str(), r)));
    write_reads(conn, name, &units, &reads.collect()).await?;
    let bound = serde_json::to_string(&units)?;
    wrote.problems_in = write_problems(conn, name, built, &bound).await?;
    sql!(
        "etl.organize.clear_owed",
        "DELETE FROM organize_owed INDEXED BY organize_owed_in_turn \
          WHERE nth BETWEEN ? AND ? AND function = ?"
    )
    .query()
    .bind(first)
    .bind(last)
    .bind(name)
    .execute(conn)
    .await?;
    Ok(wrote)
}

async fn delete(conn: &mut SqliteConnection, table: &'static Table, rows: &[&Row]) -> Result<()> {
    let keys: Vec<&str> = rows.iter().map(|r| r.key()).collect();
    // Audited: every name is a `Table` constant's, quoted.
    let sql = Sql::dynamic_on(
        sql_id!("etl.organize.delete_rows"),
        table.name,
        format!(
            "DELETE FROM {} INDEXED BY {} WHERE {} IN (SELECT value FROM json_each(?))",
            quote_ident(table.name),
            quote_ident(&format!("sqlite_autoindex_{}_1", table.name)),
            quote_ident(table.key)
        ),
    );
    let keys = serde_json::to_string(&keys)?;
    sql.query().bind(keys).execute(conn).await?;
    Ok(())
}

/// Write each of `rows`, given with its unit.
async fn insert(
    conn: &mut SqliteConnection,
    table: &'static Table,
    rows: &[(&str, &Row)],
) -> Result<()> {
    let columns = table.columns.iter();
    let names: String = columns
        .map(|c| format!(", {}", quote_ident(c.name)))
        .collect();
    let values: String = (0..table.columns.len())
        .map(|i| format!(", value ->> {}", i + 2))
        .collect();
    // Audited: every name is a `Table` constant's, quoted.
    let sql = Sql::dynamic_on(
        sql_id!("etl.organize.insert_rows"),
        table.name,
        format!(
            "INSERT INTO {} ({}, unit{names}) \
             SELECT value ->> 0, value ->> 1{values} FROM json_each(?)",
            quote_ident(table.name),
            quote_ident(table.key)
        ),
    );
    for chunk in rows.chunks(CHUNK) {
        let whole = chunk.iter().map(|(unit, row)| {
            let own = [Some(row.key()), Some(unit)].into_iter();
            own.chain(row.held.values.iter().map(Option::as_deref))
                .collect::<Vec<_>>()
        });
        let bound = serde_json::to_string(&whole.collect::<Vec<_>>())?;
        sql.query().bind(bound).execute(&mut *conn).await?;
    }
    Ok(())
}

/// Replace what `built`'s units found wrong, `units` being their names
/// bound; the scopes of all of that, before and now.
async fn write_problems(
    conn: &mut SqliteConnection,
    function: &str,
    built: &[Built],
    units: &str,
) -> Result<BTreeSet<String>> {
    type Found = (String, String, String, String);
    let had: BTreeSet<Found> = sql!(
        "etl.organize.read_units_problems",
        "SELECT unit, problem_uuid, scope_key, problem \
           FROM organize_problems INDEXED BY sqlite_autoindex_organize_problems_1 \
          WHERE function = ?1 AND unit IN (SELECT value FROM json_each(?2))"
    )
    .query_as()
    .bind(function)
    .bind(units)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .collect();
    let mut now: BTreeSet<Found> = BTreeSet::new();
    for b in built {
        for p in one_per_id(b.problems.iter().cloned()) {
            let as_json = serde_json::to_string(&p)?;
            now.insert((b.unit.clone(), p.problem_uuid, p.scope_key, as_json));
        }
    }
    let scopes = had.iter().chain(&now).map(|f| f.2.clone()).collect();
    if had == now {
        return Ok(scopes);
    }
    sql!(
        "etl.organize.delete_units_problems",
        "DELETE FROM organize_problems INDEXED BY sqlite_autoindex_organize_problems_1 \
          WHERE function = ?1 AND unit IN (SELECT value FROM json_each(?2))"
    )
    .query()
    .bind(function)
    .bind(units)
    .execute(&mut *conn)
    .await?;
    sql!(
        "etl.organize.insert_units_problems",
        "INSERT OR REPLACE INTO organize_problems (function, unit, problem_uuid, scope_key, problem) \
         SELECT ?1, value ->> 0, value ->> 1, value ->> 2, value ->> 3 FROM json_each(?2)"
    )
    .query()
    .bind(function)
    .bind(serde_json::to_string(&now)?)
    .execute(conn)
    .await?;
    Ok(scopes)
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
        "INSERT OR IGNORE INTO organize_owed (function, unit) \
         SELECT function, unit FROM organize_reads INDEXED BY organize_reads_by_row \
          WHERE table_name = ?1 AND column_name = ?2 AND value IN (SELECT value FROM json_each(?3))"
    )
    .query()
    .bind(kind.0)
    .bind(kind.1)
    .bind(serde_json::to_string(values)?)
    .execute(conn)
    .await?;
    Ok(())
}

/// The functions some unit of which asked about any of `values` of `kind`.
pub(crate) async fn functions_asking(
    conn: &mut SqliteConnection,
    kind: (&str, &str),
    values: &[String],
) -> Result<Vec<String>> {
    Ok(sql!(
        "etl.organize.list_functions_that_asked",
        "SELECT DISTINCT function FROM organize_reads INDEXED BY organize_reads_by_row \
          WHERE table_name = ?1 AND column_name = ?2 AND value IN (SELECT value FROM json_each(?3))"
    )
    .query_scalar()
    .bind(kind.0)
    .bind(kind.1)
    .bind(serde_json::to_string(values)?)
    .fetch_all(conn)
    .await?)
}

/// Which of `scopes` some unit has a problem with.
pub(crate) async fn with_problems(
    conn: &mut SqliteConnection,
    scopes: &[&str],
) -> Result<Vec<String>> {
    Ok(sql!(
        "etl.organize.list_scopes_with_problems",
        "SELECT DISTINCT scope_key FROM organize_problems INDEXED BY organize_problems_by_scope \
          WHERE scope_key IN (SELECT value FROM json_each(?))"
    )
    .query_scalar()
    .bind(serde_json::to_string(scopes)?)
    .fetch_all(conn)
    .await?)
}

/// Every problem some unit finds in one of `scopes`, or in any.
pub(crate) async fn problems_in(
    conn: &mut SqliteConnection,
    scopes: Option<&BTreeSet<String>>,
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
    let had: Vec<(String, String, String, String)> = sql!(
        "etl.organize.read_units_reads",
        "SELECT unit, table_name, column_name, value \
           FROM organize_reads INDEXED BY sqlite_autoindex_organize_reads_1 \
          WHERE function = ?1 AND unit IN (SELECT value FROM json_each(?2))"
    )
    .query_as()
    .bind(function)
    .bind(serde_json::to_string(units)?)
    .fetch_all(&mut *conn)
    .await?;
    let had = had.iter().map(|(u, t, c, v)| (&**u, &**t, &**c, &**v));
    let had: HashSet<(&str, &str, &str, &str)> = had.collect();
    let now = reads.iter();
    let now = now.map(|(unit, r)| (*unit, r.table, r.column, r.value.as_str()));
    let now: BTreeSet<(&str, &str, &str, &str)> = now.collect();
    let gone: Vec<_> = had.iter().filter(|r| !now.contains(*r)).collect();
    let added: Vec<_> = now.iter().filter(|r| !had.contains(*r)).collect();
    for chunk in gone.chunks(CHUNK) {
        sql!(
            "etl.organize.delete_reads",
            "DELETE FROM organize_reads INDEXED BY sqlite_autoindex_organize_reads_1 \
              WHERE (function, unit, table_name, column_name, value) IN (\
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
            "INSERT INTO organize_reads (function, unit, table_name, column_name, value) \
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
