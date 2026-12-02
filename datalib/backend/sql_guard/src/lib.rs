//! What keeps SQL a caller wrote to reading a store, and runs it: a
//! [`Reader`] opens the store read-only, holds every statement to an
//! authorizer that lets it do only what [`allows`] names, stops one that
//! runs past a deadline, and reads one statement a page at a time. A
//! read-only open is needed too, and not enough on its own: on one, even a
//! detached one, `SELECT dolt_creds_new()` still writes a key under
//! `~/.doltlite/creds`.
//!
//! The statement runs through rusqlite rather than sqlx, so the one the
//! authorizer checked is the one that runs, and its parameters bind by
//! name as well as by position (sqlx takes only `?` and `?NNN`). Both
//! link the same SQLite, doltlite.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rusqlite::fallible_iterator::FallibleIterator;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::limits::Limit;
use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::{Batch, Connection, OpenFlags, Statement};

/// How many virtual-machine steps pass between two looks at the clock.
const STEPS_PER_CHECK: i32 = 1000;

/// How long a read waits on a plain SQLite file another process is
/// checkpointing, as sqlx's default.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// One thing a statement asks to do, as SQLite's authorizer reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action<'a> {
    Read,
    Select,
    Recursive,
    Function(&'a str),
    Pragma(&'a str),
    /// Anything else, as a person would name it.
    Other(String),
}

impl<'a> Action<'a> {
    fn of(action: &AuthAction<'a>) -> Self {
        match *action {
            AuthAction::Read { .. } => Action::Read,
            AuthAction::Select => Action::Select,
            AuthAction::Recursive => Action::Recursive,
            AuthAction::Function { function_name } => Action::Function(function_name),
            AuthAction::Pragma { pragma_name, .. } => Action::Pragma(pragma_name),
            AuthAction::Insert { .. } | AuthAction::Update { .. } | AuthAction::Delete { .. } => {
                Action::Other("a write".to_string())
            }
            AuthAction::Attach { .. } => Action::Other("ATTACH".to_string()),
            AuthAction::Transaction { .. } => Action::Other("a transaction".to_string()),
            AuthAction::Unknown { code, .. } => {
                Action::Other(format!("an action SQLite numbers {code}"))
            }
            ref other => Action::Other(format!("{other:?}")),
        }
    }

    fn described(&self) -> String {
        match self {
            Action::Function(name) => format!("the function {name}()"),
            Action::Pragma(name) => format!("PRAGMA {name}"),
            Action::Other(what) => what.clone(),
            Action::Read | Action::Select | Action::Recursive => "a read".to_string(),
        }
    }
}

/// The functions a statement may call, by name: SQLite's that only compute
/// an answer from their arguments, the row or the connection, and
/// doltlite's that only answer. Every other function is refused, since a
/// read-only open does not stop one writing: `dolt_creds_new()` writes a
/// key under `~/.doltlite`, `dolt_dump('--file-name', …)` a file at any
/// path, and FTS4's `optimize()` rewrites the index it is called on.
/// `every_registered_function_is_allowed_or_refused_by_name` fails on a
/// function the linked engine registers that is on neither this list nor
/// the test's refused one.
const ALLOWED_FUNCTIONS: &[&str] = &[
    // Scalar.
    "abs",
    "changes",
    "char",
    "coalesce",
    "concat",
    "concat_ws",
    "format",
    "glob",
    "hex",
    "if",
    "ifnull",
    "iif",
    "instr",
    "last_insert_rowid",
    "length",
    "like",
    "likelihood",
    "likely",
    "lower",
    "ltrim",
    "max",
    "min",
    "nullif",
    "octet_length",
    "printf",
    "quote",
    "random",
    "randomblob",
    "replace",
    "round",
    "rtrim",
    "sign",
    "sqlite_compileoption_get",
    "sqlite_compileoption_used",
    "sqlite_source_id",
    "sqlite_version",
    "substr",
    "substring",
    "subtype",
    "total_changes",
    "trim",
    "typeof",
    "unhex",
    "unicode",
    "unistr",
    "unistr_quote",
    "unlikely",
    "upper",
    "zeroblob",
    // Aggregate.
    "avg",
    "count",
    "group_concat",
    "string_agg",
    "sum",
    "total",
    // Window.
    "cume_dist",
    "dense_rank",
    "first_value",
    "lag",
    "last_value",
    "lead",
    "nth_value",
    "ntile",
    "percent_rank",
    "rank",
    "row_number",
    // Date and time.
    "current_date",
    "current_time",
    "current_timestamp",
    "date",
    "datetime",
    "julianday",
    "strftime",
    "time",
    "timediff",
    "unixepoch",
    // JSON, and its `->` and `->>` operators.
    "->",
    "->>",
    "json",
    "json_array",
    "json_array_insert",
    "json_array_length",
    "json_error_position",
    "json_extract",
    "json_group_array",
    "json_group_object",
    "json_insert",
    "json_object",
    "json_patch",
    "json_pretty",
    "json_quote",
    "json_remove",
    "json_replace",
    "json_set",
    "json_type",
    "json_valid",
    "jsonb",
    "jsonb_array",
    "jsonb_array_insert",
    "jsonb_extract",
    "jsonb_group_array",
    "jsonb_group_object",
    "jsonb_insert",
    "jsonb_object",
    "jsonb_patch",
    "jsonb_remove",
    "jsonb_replace",
    "jsonb_set",
    // Full-text search: `MATCH` and the ranking and snippet functions.
    "bm25",
    "fts5_get_locale",
    "fts5_insttoken",
    "fts5_locale",
    "fts5_source_id",
    "highlight",
    "match",
    "matchinfo",
    "offsets",
    "snippet",
    // R*Tree's read-only inspection.
    "rtreecheck",
    "rtreedepth",
    "rtreenode",
    // Doltlite's that only answer.
    "active_branch",
    "dolt_hashof",
    "dolt_hashof_catalog",
    "dolt_hashof_db",
    "dolt_hashof_index",
    "dolt_hashof_table",
    "dolt_merge_base",
    "dolt_version",
];

/// The pragmas a `pragma_<name>(…)` table may read: what a table, an index
/// or the engine holds.
const READ_PRAGMAS: &[&str] = &[
    "table_info",
    "table_xinfo",
    "table_list",
    "index_list",
    "index_info",
    "index_xinfo",
    "foreign_key_list",
    "function_list",
    "module_list",
    "pragma_list",
    "collation_list",
    "compile_options",
];

pub fn allows(action: &Action) -> bool {
    match action {
        Action::Read | Action::Select | Action::Recursive => true,
        Action::Function(name) => ALLOWED_FUNCTIONS
            .iter()
            .any(|f| f.eq_ignore_ascii_case(name)),
        Action::Pragma(name) => READ_PRAGMAS.iter().any(|p| p.eq_ignore_ascii_case(name)),
        Action::Other(_) => false,
    }
}

/// A value SQLite holds: what a row's cell is, and what a parameter binds.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

/// A statement's parameter values: a list for `?` and `?NNN`, or names for
/// `:x`, `@x` and `$x`, each keyed with or without its sigil.
#[derive(Debug, Clone, PartialEq)]
pub enum Params {
    ByPosition(Vec<Value>),
    ByName(Vec<(String, Value)>),
}

/// Why a statement was not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The authorizer said no; what it refused.
    Refused(String),
    /// More than one statement, or none.
    NotOneStatement,
    /// The parameters sent do not fit the statement's.
    Params(String),
    /// SQLite could not prepare or run it: a syntax error, a missing
    /// table, the deadline.
    Sql(String),
}

/// One page of a statement's rows.
#[derive(Debug, Clone, PartialEq)]
pub struct Read {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    /// Whether a row follows the last one here.
    pub more: bool,
}

/// One page to read: rows `offset ..` of the statement, at most `limit` of
/// them, stopping early once their values pass `max_bytes`.
#[derive(Debug, Clone, Copy)]
pub struct Window {
    pub offset: u64,
    pub limit: usize,
    pub max_bytes: usize,
}

/// A store opened read-only, with the authorizer and the deadline on it
/// and no database attachable. Every call on it blocks; it closes on drop.
pub struct Reader {
    conn: Connection,
    /// What the authorizer last refused, for the message.
    refused: Arc<Mutex<Option<String>>>,
}

impl Reader {
    /// Open the file SQLite names `name`, read-only: a literal path, or
    /// `<path>@<commit>` for a doltlite revision
    /// (`datalib_sqlite_open::literal`, `::revision_name`). A statement
    /// still running at `deadline` is interrupted.
    pub fn open(name: &Path, deadline: Instant) -> Result<Reader, String> {
        let shown = name.display();
        // Without SQLITE_OPEN_URI the name is a file's, never a URI; the
        // callers' names are absolute or start `./`, so none reads as
        // `:memory:`.
        let conn = Connection::open_with_flags(name, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| format!("open {shown}: {}", said(&e)))?;
        let refused = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&refused);
        let guarded = conn
            .busy_timeout(BUSY_TIMEOUT)
            .and_then(|()| conn.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0))
            .and_then(|_| {
                conn.progress_handler(STEPS_PER_CHECK, Some(move || Instant::now() >= deadline))
            })
            .and_then(|()| {
                conn.authorizer(Some(move |context: AuthContext<'_>| {
                    let action = Action::of(&context.action);
                    if allows(&action) {
                        return Authorization::Allow;
                    }
                    *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(action.described());
                    Authorization::Deny
                }))
            });
        guarded.map_err(|e| format!("install the read-only authorizer: {}", said(&e)))?;
        Ok(Reader { conn, refused })
    }

    /// One page of `sql`'s rows, its parameters bound from `params`. The
    /// statement must be one the authorizer allows, and only one.
    pub fn read(&mut self, sql: &str, params: &Params, window: Window) -> Result<Read, Refusal> {
        let paged = paged(sql, window.offset, window.limit);
        let mut statement = self.prepare(&paged)?;
        let names: Vec<Option<String>> = (1..=statement.parameter_count())
            .map(|i| statement.parameter_name(i).map(str::to_string))
            .collect();
        for (i, value) in (1..).zip(ordered(params, &names).map_err(Refusal::Params)?) {
            statement
                .raw_bind_parameter(i, ToSqlOutput::Borrowed(bound(&value)))
                .map_err(|e| Refusal::Params(format!("bind parameter {i}: {}", said(&e))))?;
        }
        let columns: Vec<String> = statement
            .column_names()
            .into_iter()
            .map(str::to_string)
            .collect();
        let mut rows = Vec::new();
        let mut bytes = 0;
        let mut stepping = statement.raw_query();
        loop {
            let row = match stepping.next() {
                Ok(Some(row)) => row,
                Ok(None) => {
                    return Ok(Read {
                        columns,
                        rows,
                        more: false,
                    })
                }
                Err(e) => return Err(Refusal::Sql(said(&e))),
            };
            if rows.len() == window.limit || bytes > window.max_bytes {
                return Ok(Read {
                    columns,
                    rows,
                    more: true,
                });
            }
            let row: Vec<Value> = (0..columns.len())
                .map(|i| row.get_ref(i).map(cell))
                .collect::<Result<_, _>>()
                .map_err(|e| Refusal::Sql(said(&e)))?;
            bytes += row.iter().map(Value::size).sum::<usize>();
            rows.push(row);
        }
    }

    /// Whether `sql`, as it is, is one statement the authorizer allows;
    /// runs nothing.
    pub fn check(&mut self, sql: &str) -> Result<(), Refusal> {
        self.prepare(sql).map(drop)
    }

    fn prepare(&self, sql: &str) -> Result<Statement<'_>, Refusal> {
        // SQLite reads the text only up to a NUL, and would ignore the rest.
        if sql.contains('\0') {
            return Err(Refusal::Sql("the SQL holds a NUL byte".into()));
        }
        self.take_refused();
        let mut batch = Batch::new(&self.conn, sql);
        let statement = match batch.next() {
            Ok(Some(statement)) => statement,
            Ok(None) => return Err(Refusal::NotOneStatement),
            Err(e) => {
                return Err(match self.take_refused() {
                    Some(refused) => Refusal::Refused(refused),
                    None => Refusal::Sql(said(&e)),
                })
            }
        };
        // Preparing what follows runs nothing; whatever it is, a second
        // statement, a refused one or one SQLite cannot read, it is more
        // than one statement. Comments and whitespace prepare to none.
        if !matches!(batch.next(), Ok(None)) {
            return Err(Refusal::NotOneStatement);
        }
        // A second lock behind the authorizer, which already refused any
        // statement that writes.
        if !statement.readonly() {
            return Err(Refusal::Refused("a write".into()));
        }
        Ok(statement)
    }

    fn take_refused(&self) -> Option<String> {
        self.refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

/// SQLite's own message for an error, without rusqlite's wrapping.
fn said(error: &rusqlite::Error) -> String {
    match error {
        rusqlite::Error::SqliteFailure(_, Some(message)) => message.clone(),
        other => other.to_string(),
    }
}

fn bound(value: &Value) -> ValueRef<'_> {
    match value {
        Value::Null => ValueRef::Null,
        Value::Integer(n) => ValueRef::Integer(*n),
        Value::Real(f) => ValueRef::Real(*f),
        Value::Text(s) => ValueRef::Text(s.as_bytes()),
        Value::Blob(b) => ValueRef::Blob(b),
    }
}

fn cell(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(n) => Value::Integer(n),
        ValueRef::Real(f) => Value::Real(f),
        ValueRef::Text(t) => Value::Text(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => Value::Blob(b.to_vec()),
    }
}

impl Value {
    /// About how many bytes the value holds, for a page's size.
    fn size(&self) -> usize {
        8 + match self {
            Value::Text(s) => s.len(),
            Value::Blob(b) => b.len(),
            Value::Null | Value::Integer(_) | Value::Real(_) => 0,
        }
    }
}

/// The caller's statement as one page of itself, asking one row past the
/// page so the reader knows whether another follows. A trailing `;` is
/// dropped; anything after the statement is refused when it is prepared.
pub fn paged(sql: &str, offset: u64, limit: usize) -> String {
    let body = sql.trim_end().trim_end_matches(';').trim_end();
    format!(
        "SELECT * FROM (\n{body}\n) LIMIT {} OFFSET {offset}",
        limit + 1
    )
}

/// The value of each parameter, in index order: `names[i]` is parameter
/// `i + 1`'s name as SQLite reports it (`:x`, `@x`, `$x`, `?3`), or `None`
/// for a bare `?`. Every parameter needs a value and every value a
/// parameter, so a misspelt name is an error rather than a NULL.
pub fn ordered(params: &Params, names: &[Option<String>]) -> Result<Vec<Value>, String> {
    let is_named = |name: &Option<String>| name.as_deref().is_some_and(|n| !n.starts_with('?'));
    match params {
        Params::ByPosition(values) => {
            if let Some(named) = names
                .iter()
                .find(|n| is_named(n))
                .and_then(Option::as_deref)
            {
                return Err(format!(
                    "{named} is a named parameter: send params as an object, {{\"{}\": …}}",
                    &named[1..]
                ));
            }
            if values.len() != names.len() {
                return Err(format!(
                    "the statement has {} parameter(s) and params holds {}",
                    names.len(),
                    values.len()
                ));
            }
            Ok(values.clone())
        }
        Params::ByName(pairs) => {
            let mut used = vec![false; pairs.len()];
            let mut values = Vec::with_capacity(names.len());
            let mut missing = Vec::new();
            for (i, name) in (1..).zip(names) {
                let Some(name) = name.as_deref().filter(|n| !n.starts_with('?')) else {
                    return Err(format!(
                        "parameter {i} is a `?`, which takes its value by position: \
                         name it (`:x`) or send params as a list"
                    ));
                };
                let bare = &name[1..];
                let found: Vec<usize> = (0..pairs.len())
                    .filter(|&k| pairs[k].0 == name || pairs[k].0 == bare)
                    .collect();
                match found[..] {
                    [k] => {
                        used[k] = true;
                        values.push(pairs[k].1.clone());
                    }
                    [] => missing.push(name.to_string()),
                    _ => return Err(format!("params gives {name} twice, as {bare} and {name}")),
                }
            }
            if !missing.is_empty() {
                return Err(format!("params has no value for {}", missing.join(", ")));
            }
            let unused: Vec<&str> = (0..pairs.len())
                .filter(|&k| !used[k])
                .map(|k| pairs[k].0.as_str())
                .collect();
            if !unused.is_empty() {
                return Err(format!(
                    "the statement has no parameter {}",
                    unused.join(", ")
                ));
            }
            Ok(values)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The functions the linked engine registers that a statement may not
    /// call: doltlite's that write, move a branch or reach past the store,
    /// and SQLite's that load code, write or do nothing a read needs.
    const REFUSED_FUNCTIONS: &[&str] = &[
        "dolt_add",
        "dolt_branch",
        "dolt_checkout",
        "dolt_cherry_pick",
        "dolt_clean",
        "dolt_clone",
        "dolt_commit",
        "dolt_commit_all",
        "dolt_config",
        "dolt_conflicts_resolve",
        "dolt_connect_branch",
        "dolt_creds",
        "dolt_creds_bind",
        "dolt_creds_export",
        "dolt_creds_import",
        "dolt_creds_new",
        "dolt_creds_rm",
        "dolt_creds_use",
        "dolt_default_branch",
        "dolt_dump",
        "dolt_fetch",
        "dolt_gc",
        "dolt_merge",
        "dolt_pull",
        "dolt_push",
        "dolt_rebase",
        "dolt_rebase_commit_check",
        "dolt_remote",
        "dolt_reset",
        "dolt_revert",
        "dolt_tag",
        "dolt_verify_constraints",
        "doltlite_engine",
        // Loads a shared library.
        "load_extension",
        // Registers a tokenizer from a pointer.
        "fts3_tokenizer",
        // Hands out FTS5's API as a pointer.
        "fts5",
        // FTS4's index merge, a write.
        "optimize",
        // Writes to SQLite's error log.
        "sqlite_log",
    ];

    /// A function is allowed only by name, whatever its case: doltlite's
    /// that write a file or reach past the store, and any name not on the
    /// list, stay out.
    #[test]
    fn functions_are_allowed_by_name_and_every_other_is_refused() {
        for refused in REFUSED_FUNCTIONS.iter().copied().chain([
            "DOLT_PUSH",
            "Dolt_Dump",
            "vec1_train",
            "writefile",
            "no_such_function",
        ]) {
            assert!(!allows(&Action::Function(refused)), "{refused}");
        }
        for allowed in
            ALLOWED_FUNCTIONS
                .iter()
                .copied()
                .chain(["Dolt_HashOf_Table", "COUNT", "Json_Extract"])
        {
            assert!(allows(&Action::Function(allowed)), "{allowed}");
        }
        assert!(allows(&Action::Pragma("table_info")));
        assert!(!allows(&Action::Pragma("writable_schema")));
        assert!(!allows(&Action::Other("ATTACH".into())));
        assert!(!allows(&Action::Other("a write".into())));
    }

    /// No name is on both lists.
    #[test]
    fn no_function_is_both_allowed_and_refused() {
        let both: Vec<&str> = ALLOWED_FUNCTIONS
            .iter()
            .copied()
            .filter(|f| REFUSED_FUNCTIONS.contains(f))
            .collect();
        assert!(both.is_empty(), "{both:?}");
    }

    /// Writes a store with one table: a doltlite store at a plain path, a
    /// plain SQLite file through `file:…?doltlite_engine=sqlite`.
    fn write_store(name: &str) {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_URI;
        let conn = Connection::open_with_flags(name, flags).expect(name);
        conn.execute_batch("CREATE TABLE t(x)").expect(name);
        conn.close().map_err(|(_, e)| e).expect(name);
    }

    /// Every function name a guarded connection to `path` has registered.
    fn registered_functions(path: &Path) -> Vec<String> {
        let deadline = Instant::now() + std::time::Duration::from_secs(30);
        let mut reader = Reader::open(path, deadline).unwrap();
        let read = reader
            .read(
                "SELECT DISTINCT name FROM pragma_function_list ORDER BY name",
                &Params::ByPosition(vec![]),
                Window {
                    offset: 0,
                    limit: 10_000,
                    max_bytes: usize::MAX,
                },
            )
            .unwrap();
        assert!(!read.more);
        read.rows
            .into_iter()
            .map(|row| match &row[..] {
                [Value::Text(name)] => name.to_ascii_lowercase(),
                other => panic!("a function_list row: {other:?}"),
            })
            .collect()
    }

    /// Every function the linked engine registers, on a doltlite store and
    /// on a plain SQLite file, is on one list or the other, so an engine
    /// that registers a new one fails here until someone decides which.
    #[test]
    fn every_registered_function_is_allowed_or_refused_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let doltlite = dir.path().join("store.doltlite_db");
        let plain = dir.path().join("store.sqlite");
        write_store(doltlite.to_str().unwrap());
        write_store(&format!(
            "file:{}?doltlite_engine=sqlite",
            plain.to_str().unwrap()
        ));
        let mut unlisted = Vec::new();
        for path in [&doltlite, &plain] {
            for name in registered_functions(path) {
                let listed = ALLOWED_FUNCTIONS.contains(&name.as_str())
                    || REFUSED_FUNCTIONS.contains(&name.as_str());
                if !listed && !unlisted.contains(&name) {
                    unlisted.push(name);
                }
            }
        }
        assert!(
            unlisted.is_empty(),
            "registered but on neither ALLOWED_FUNCTIONS nor REFUSED_FUNCTIONS: {unlisted:?}"
        );
    }

    /// On a guarded connection `dolt_dump` is refused before it runs, and
    /// the JSON operators, `LIKE` and `json_each` still read.
    #[test]
    fn a_guarded_connection_refuses_dolt_dump_at_prepare() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store.doltlite_db");
        write_store(store.to_str().unwrap());
        let deadline = Instant::now() + std::time::Duration::from_secs(30);
        let mut reader = Reader::open(&store, deadline).unwrap();
        let dumped = dir.path().join("dumped.sql");
        let dump = format!(
            "SELECT dolt_dump('--file-name', '{}')",
            dumped.to_str().unwrap()
        );
        assert_eq!(
            reader.check(&dump),
            Err(Refusal::Refused("the function dolt_dump()".into()))
        );
        assert!(!dumped.exists());
        for read in [
            "SELECT '{\"a\": 1}' ->> '$.a'",
            "SELECT 'x' LIKE 'x%'",
            "SELECT value FROM json_each('[1, 2]')",
        ] {
            assert_eq!(reader.check(read), Ok(()), "{read}");
        }
    }

    /// One statement and nothing after it but whitespace or a comment; a
    /// second statement is refused as one, whatever it would have done.
    #[test]
    fn only_one_statement_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store.doltlite_db");
        write_store(store.to_str().unwrap());
        let deadline = Instant::now() + std::time::Duration::from_secs(30);
        let mut reader = Reader::open(&store, deadline).unwrap();
        for one in [
            "SELECT 1",
            "SELECT 1;",
            "SELECT 1; -- a note\n",
            "SELECT 1;\n\n",
        ] {
            assert_eq!(reader.check(one), Ok(()), "{one:?}");
        }
        for not_one in [
            "",
            "-- only a note",
            "SELECT 1; SELECT 2",
            "SELECT 1; DELETE FROM t",
            "SELECT 1; SELECT dolt_creds_new()",
            "SELECT 1; not sql at all",
        ] {
            assert_eq!(
                reader.check(not_one),
                Err(Refusal::NotOneStatement),
                "{not_one:?}"
            );
        }
        assert_eq!(
            reader.check("SELECT 1\0; DELETE FROM t"),
            Err(Refusal::Sql("the SQL holds a NUL byte".into()))
        );
        assert_eq!(
            reader.check("DELETE FROM t"),
            Err(Refusal::Refused("a write".into()))
        );
    }

    fn names(names: &[Option<&str>]) -> Vec<Option<String>> {
        names.iter().map(|n| n.map(str::to_string)).collect()
    }

    fn by_name(pairs: &[(&str, i64)]) -> Params {
        Params::ByName(
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), Value::Integer(*v)))
                .collect(),
        )
    }

    /// A name binds with or without its sigil, every parameter SQLite
    /// numbers for it, and a name used twice in the statement is one
    /// parameter to SQLite, so one value.
    #[test]
    fn a_named_parameter_takes_its_value_by_name_with_or_without_its_sigil() {
        let stmt = names(&[Some(":who"), Some("@n"), Some("$tag")]);
        assert_eq!(
            ordered(&by_name(&[("n", 2), (":who", 1), ("tag", 3)]), &stmt),
            Ok(vec![
                Value::Integer(1),
                Value::Integer(2),
                Value::Integer(3)
            ])
        );
        assert_eq!(
            ordered(&Params::ByPosition(vec![Value::Null]), &names(&[None])),
            Ok(vec![Value::Null])
        );
        assert_eq!(
            ordered(
                &Params::ByPosition(vec![Value::Null, Value::Integer(1)]),
                &names(&[None, Some("?2")])
            ),
            Ok(vec![Value::Null, Value::Integer(1)])
        );
    }

    #[test]
    fn a_parameter_without_a_value_or_a_value_without_a_parameter_is_refused() {
        let stmt = names(&[Some(":who"), Some(":n")]);
        let refused = |params: &Params, stmt: &[Option<String>], says: &str| {
            let err = ordered(params, stmt).expect_err(says);
            assert!(err.contains(says), "{err:?} should say {says:?}");
        };
        refused(&by_name(&[("who", 1)]), &stmt, "no value for :n");
        refused(
            &by_name(&[("who", 1), ("n", 2), ("nn", 3)]),
            &stmt,
            "no parameter nn",
        );
        refused(
            &by_name(&[("who", 1), (":who", 1), ("n", 2)]),
            &stmt,
            "twice",
        );
        refused(&by_name(&[("x", 1)]), &names(&[None]), "by position");
        refused(
            &Params::ByPosition(vec![Value::Null, Value::Null]),
            &stmt,
            "send params as an object, {\"who\"",
        );
        refused(
            &Params::ByPosition(vec![]),
            &names(&[None]),
            "1 parameter(s) and params holds 0",
        );
    }
}
