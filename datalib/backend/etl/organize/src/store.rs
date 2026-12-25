//! The tables this crate keeps beside the nodes: the helper tables, who
//! emitted each node, what each unit read, which units are owed, and the
//! raw commit all of that is for. One transaction moves the commit and records what it owes, so a
//! run that stops leaves a store that says exactly what is left.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use anyhow::{ensure, Context, Result};
use datalib_etl::doltlite_raw::quote_ident;
use datalib_etl_render::indexed_markdown::ORGANIZE_PREFIX;
use datalib_schema::data_dictionary::{rows, MeaningRow, Says};
use datalib_sql::{sql, sql_id, Sql};
use futures::TryStreamExt as _;
use sqlx::{SqliteConnection, SqlitePool};

use crate::reader::{row_at, row_columns, Built, Read, WHOLE};
use crate::table::{Holds, Row, Table};
use crate::{Function, Source, Units};

/// Values bound in one JSON array.
const CHUNK: usize = 5_000;

const BOOKKEEPING: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS organize_raw_cursor (\
     id INTEGER PRIMARY KEY CHECK (id = 1), raw_store TEXT NOT NULL, raw_commit TEXT NOT NULL, \
     raw_tree TEXT NOT NULL, stamp TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS organize_functions (\
     fn TEXT NOT NULL, tbl TEXT NOT NULL, col TEXT NOT NULL, position INTEGER NOT NULL, \
     writes TEXT, PRIMARY KEY (fn, tbl, col))",
    "CREATE TABLE IF NOT EXISTS organize_nodes (\
     uuid TEXT PRIMARY KEY NOT NULL, fn TEXT NOT NULL, unit TEXT NOT NULL)",
    "CREATE INDEX IF NOT EXISTS organize_nodes_by_unit ON organize_nodes (fn, unit)",
    "CREATE TABLE IF NOT EXISTS organize_owed (\
     fn TEXT NOT NULL, unit TEXT NOT NULL, PRIMARY KEY (fn, unit))",
    "CREATE TABLE IF NOT EXISTS organize_reads (\
     fn TEXT NOT NULL, unit TEXT NOT NULL, tbl TEXT NOT NULL, col TEXT NOT NULL, \
     value TEXT NOT NULL, PRIMARY KEY (fn, unit, tbl, col, value))",
    "CREATE INDEX IF NOT EXISTS organize_reads_by_row ON organize_reads (tbl, col, value)",
    "CREATE TABLE IF NOT EXISTS organize_problems (\
     fn TEXT NOT NULL, unit TEXT NOT NULL, problem_uuid TEXT NOT NULL, \
     scope_key TEXT NOT NULL, problem TEXT NOT NULL, PRIMARY KEY (fn, unit, problem_uuid))",
    "CREATE INDEX IF NOT EXISTS organize_problems_by_scope ON organize_problems (scope_key)",
];

const SHAPE: &str = "CREATE TABLE IF NOT EXISTS organize_shape (ddl TEXT PRIMARY KEY NOT NULL)";

/// What the tables above hold, for the store's `data_dictionary`.
const SAYS: &[Says] = &[
    (
        "organize_raw_cursor",
        &[
            (
                "*",
                "The raw store this one is made from, and how far it has followed it. One row. \
                 Every raw table that `organize_functions` and `organize_reads` name is there.",
            ),
            ("id", "Always 1."),
            (
                "raw_store",
                "The raw store's file, from the library's folder. Made from any other, everything \
                 is made again.",
            ),
            (
                "raw_commit",
                "The commit of the raw store that `organize_owed` was worked out for.",
            ),
            ("raw_tree", "A hash of all the raw store held at that commit."),
            (
                "stamp",
                "All else that decides what this store holds, as JSON: the version of the code, \
                 its settings, and how each raw table was declared. When it changes, everything \
                 is made again.",
            ),
        ],
    ),
    (
        "organize_functions",
        &[
            (
                "*",
                "The functions that turn raw rows into nodes. Each is run once for each of its \
                 units: a unit is a distinct value of the column `col` of the table `tbl`. So \
                 the rows a node is of are those of `tbl` whose `col` is the node's \
                 `organize_nodes.unit`. One row for each column a function's units come from. A \
                 version of Datalib with other functions makes everything again.",
            ),
            ("fn", "The function's name."),
            (
                "tbl",
                "The table its units are named in: one of this store where the name starts with \
                 `organize_`, else one of the raw store. Empty for a function that is always run \
                 just once.",
            ),
            (
                "col",
                "The column of `tbl` that holds them; where `tbl` is empty, the one unit itself.",
            ),
            ("position", "The order they are run in, from 0."),
            (
                "writes",
                "The table of this store it writes rows to, for the functions after it. NULL for \
                 one that makes only nodes.",
            ),
        ],
    ),
    (
        "organize_nodes",
        &[
            (
                "*",
                "What each node was made from. To go back to its raw row, look its `fn` up in \
                 `organize_functions`. What else went into it is in `organize_reads`, under the \
                 same `fn` and `unit`. A node that is a problem is not here: `problem_nodes` says \
                 what it is about, and `organize_problems` which unit found it, if one did.",
            ),
            ("uuid", "The node, a `datalib_nodes.uuid`."),
            ("fn", "The function that made it."),
            ("unit", "The unit it was made for."),
        ],
    ),
    (
        "organize_owed",
        &[
            ("*", "The units still to be run. Empty when the store is up to date."),
            ("fn", "The function."),
            ("unit", "The unit."),
        ],
    ),
    (
        "organize_reads",
        &[
            (
                "*",
                "What each unit looked up besides the rows that name it, which \
                 `organize_functions` says how to find: the rows of `tbl` whose `col` is \
                 `value`, whether or not there were any. When such a row changes, the unit is \
                 run again.",
            ),
            ("fn", "The function."),
            ("unit", "The unit."),
            (
                "tbl",
                "The table: one of this store where the name starts with `organize_` or is \
                 `datalib_nodes`, else one of the raw store. For `datalib_nodes` and \
                 `document_uuid`, the unit read only what the document's other nodes add up to: \
                 how many, from when to when, who, how it starts.",
            ),
            ("col", "The column, or `*` where the unit read the whole table."),
            ("value", "The value looked for; empty where `col` is `*`."),
        ],
    ),
    (
        "organize_problems",
        &[
            (
                "*",
                "What each unit found wrong. Each is a node too, in `problem_nodes`.",
            ),
            ("fn", "The function."),
            ("unit", "The unit."),
            ("problem_uuid", "The problem's id."),
            (
                "scope_key",
                "What it was found in, as `problem_nodes.scope_key`: a node's uuid, or a raw row \
                 as `<table>:<id>`.",
            ),
            ("problem", "The problem, as JSON."),
        ],
    ),
    (
        "organize_shape",
        &[
            ("*", "How the tables named `organize_…` were declared. One row."),
            (
                "ddl",
                "The declarations. When a version of Datalib has others, it makes the tables again.",
            ),
        ],
    ),
];

/// What every table this crate keeps in `source`'s store holds, in words.
pub(crate) fn meanings(source: &dyn Source) -> Vec<MeaningRow> {
    let helpers = source.functions().iter().filter_map(|f| f.writes);
    let helpers = helpers.map(|h| (h.table.name, h.says));
    rows(SAYS.iter().copied().chain(helpers))
}

/// Every table `source` writes, besides the nodes.
pub(crate) fn written(source: &dyn Source) -> Vec<&'static Table> {
    let functions = source.functions().iter();
    functions.filter_map(Function::helper).collect()
}

/// How every table this crate keeps in `source`'s store is declared.
fn declared(source: &dyn Source) -> Vec<String> {
    let bookkeeping = BOOKKEEPING.iter().map(|s| s.to_string());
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
    make(SHAPE).query().execute(&mut *conn).await?;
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
                f.helper().map(|t| t.name.to_string()),
            ));
        }
    }
    let had: Vec<Declared> = sql!(
        "etl.organize.read_functions",
        "SELECT fn, tbl, col, position, writes FROM organize_functions"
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
        "INSERT INTO organize_functions (fn, tbl, col, position, writes) \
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

/// Owe every unit `function` has written, emitted or read for, and every
/// one its sources name now.
pub(crate) async fn owe_everything(
    raw: &SqlitePool,
    conn: &mut SqliteConnection,
    source: &dyn Source,
    function: &Function,
) -> Result<()> {
    let name = function.name;
    sql!(
        "etl.organize.owe_units_recorded",
        "INSERT OR IGNORE INTO organize_owed (fn, unit) \
         SELECT fn, unit FROM organize_nodes INDEXED BY organize_nodes_by_unit WHERE fn = ?1 \
         UNION SELECT fn, unit FROM organize_reads WHERE fn = ?1 \
         UNION SELECT fn, unit FROM organize_problems WHERE fn = ?1"
    )
    .query()
    .bind(name)
    .execute(&mut *conn)
    .await?;
    let written = written(source);
    let own_units = function.helper().map(|t| (t, "unit"));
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
            format!("DELETE FROM {table} WHERE fn NOT IN (SELECT value FROM json_each(?))"),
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
            row_columns(table, ""),
            quote_ident(table.name),
            index_by(table, "unit")
        ),
    );
    let found = sql.query().bind(units).fetch_all(conn).await?;
    let rows = found.iter().filter_map(|r| row_at(table, r, 0).transpose());
    rows.map(|row| row.map(|r| (r.key.clone(), r))).collect()
}

/// Replace all that `built`'s units own by what they came to, record what
/// they read, and owe whoever read a row that moved. A unit that failed
/// keeps the rows it had, and is owed again only when something it read
/// changes: it is a pure function, so asking again would fail again.
pub(crate) async fn write(
    conn: &mut SqliteConnection,
    source: &dyn Source,
    function: &Function,
    built: &[Built],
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
                row.key.starts_with(&b.unit),
                "{name} {:?} writes {:?} of {table}: a row's key starts with its unit",
                b.unit,
                row.key
            );
            let twice = now.insert(&row.key, (&b.unit, row));
            ensure!(
                twice.is_none(),
                "{name} writes {} of {table} twice",
                row.key
            );
        }
    }
    if let Some(table) = function.helper() {
        let done: Vec<&str> = done.iter().map(|b| b.unit.as_str()).collect();
        let had = held(conn, table, &serde_json::to_string(&done)?).await?;
        let mut watch = Watch::new(conn, source, written(source)).await?;
        let same = |key: &str| {
            let now = now.get(key).map(|(_, row)| &row.values);
            now.is_some() && now == had.get(key).map(|row| &row.values)
        };
        let gone: Vec<&Row> = had.values().filter(|r| !same(&r.key)).collect();
        let new: Vec<(&str, &Row)> = now.values().copied().collect();
        let new: Vec<_> = new.into_iter().filter(|(_, r)| !same(&r.key)).collect();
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
        "DELETE FROM organize_owed WHERE fn = ? AND unit IN (SELECT value FROM json_each(?))"
    )
    .query()
    .bind(name)
    .bind(&bound)
    .execute(conn)
    .await?;
    Ok(wrote)
}

async fn delete(conn: &mut SqliteConnection, table: &'static Table, rows: &[&Row]) -> Result<()> {
    let keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
    // Audited: every name is a `Table` constant's, quoted.
    let sql = Sql::dynamic_on(
        sql_id!("etl.organize.delete_rows"),
        table.name,
        format!(
            "DELETE FROM {} WHERE {} IN (SELECT value FROM json_each(?))",
            quote_ident(table.name),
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
            let own = [Some(row.key.as_str()), Some(unit)].into_iter();
            own.chain(row.values.iter().map(Option::as_deref))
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
        let as_json = serde_json::to_string(p)?;
        let (id, scope) = (p.problem_uuid.clone(), p.scope_key.clone());
        now.insert((b.unit.clone(), id, scope, as_json));
    }
    let scopes = had.iter().chain(&now).map(|f| f.2.clone()).collect();
    if had == now {
        return Ok(scopes);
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

/// The functions some unit of which asked about any of `values` of `kind`.
pub(crate) async fn functions_asking(
    conn: &mut SqliteConnection,
    kind: (&str, &str),
    values: &[String],
) -> Result<Vec<String>> {
    Ok(sql!(
        "etl.organize.list_functions_that_asked",
        "SELECT DISTINCT fn FROM organize_reads INDEXED BY organize_reads_by_row \
          WHERE tbl = ?1 AND col = ?2 AND value IN (SELECT value FROM json_each(?3))"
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
