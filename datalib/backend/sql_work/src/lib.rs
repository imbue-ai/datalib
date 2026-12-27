//! Counts what every SQLite statement in this process does, under the name
//! it carries (`datalib_sql`): how often it ran, the rows it answered and
//! the rows each of its loops visited, by the table or index the loop read,
//! and its time. It logs the statements that did much work for what they
//! answered: the statement, the file, the shape of its parameters and
//! SQLite's own counters. A line names work, not seconds, so a cold disk, a
//! lock or a busy machine cannot make a good plan look bad or a bad plan
//! look good (docs/dev/logging.md). A statement that runs for tens of
//! seconds is logged while it runs, by its name and its file ([`running`]).
//!
//! [`install`] once, before the first connection opens, and every
//! connection this process opens afterwards is counted. [`totals`] is what
//! this process's statements came to, by name; a server asks [`counted`]
//! what one request's statements did; a test can [`record_under`] a folder
//! to read each statement's work back.

pub mod budget;
mod census;
pub mod judge;
pub mod params;
mod recording;
mod rows_read;
mod running;
mod stmt;
mod totals;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_uint, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Once;

use libsqlite3_sys as ffi;
use stmt::{borrowed, Stmt};

pub use budget::Budget;
pub use judge::Work;
pub use recording::{grew, record_under, Ran, Recording};
pub use rows_read::{
    counted, counted_blocking, header_value, with_count, Counted, ROWS_READ_HEADER, SQL_WORK_HEADER,
};
pub use running::FIRST_SAID_AFTER;
pub use totals::{merge_into, series, since, totals, ByTag, OneRun, Series, TagWork};

/// The target of every line this writes. The runner sums the heavy
/// statements, which are the ones at `warn`, per attempt.
pub const TARGET: &str = "datalib::sql_work";

/// Set to anything but empty to log each heavy statement with its values
/// in place, for a debugging session on one's own library. Values can be a
/// person's words, addresses or ids, so the default is their shapes.
pub const VALUES_ENV: &str = datalib_env::DATALIB_SQL_VALUES;

/// Names a folder to record, in one file per process, every statement that
/// read or wrote rows and whether it walked a whole table or index: the
/// fixture sync's census, which `tests/fixtures/sql_scans_allowed.toml` is
/// checked against.
pub const CENSUS_ENV: &str = datalib_env::DATALIB_SQL_CENSUS;

/// The longest statement text a line carries.
const SQL_CHARS: usize = 4_000;

/// The most parameter shapes a line names; a batched insert binds tens of
/// thousands.
const PARAM_SHAPES: usize = 64;

/// The table-valued functions a statement is handed a set of keys through.
/// A loop over one visits the keys, not a table.
const SET_FUNCTIONS: [&str; 2] = ["json_each", "json_tree"];

static INSTALLED: AtomicBool = AtomicBool::new(false);

pub(crate) fn installed() -> bool {
    INSTALLED.load(Ordering::Relaxed)
}

/// Counts every statement of every connection this process opens from now
/// on. Calling it again does nothing.
pub fn install() {
    install_saying_after(FIRST_SAID_AFTER);
}

/// [`install`], with how long a statement runs before it is first logged as
/// still running.
pub fn install_saying_after(first: std::time::Duration) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        running::watch(first);
        // Safety: `on_open` is an entry point SQLite may call for every
        // connection, from any thread, for the process's life.
        let rc = unsafe { ffi::sqlite3_auto_extension(Some(on_open)) };
        if rc != 0 {
            tracing::error!(target: TARGET, rc, "could not count SQLite statements");
            return;
        }
        INSTALLED.store(true, Ordering::Relaxed);
    });
}

unsafe extern "C" fn on_open(
    db: *mut ffi::sqlite3,
    _err: *mut *mut c_char,
    _api: *const ffi::sqlite3_api_routines,
) -> c_int {
    // Safety: `db` is the connection SQLite is opening.
    unsafe {
        ffi::sqlite3_trace_v2(
            db,
            ffi::SQLITE_TRACE_STMT | ffi::SQLITE_TRACE_PROFILE | ffi::SQLITE_TRACE_ROW,
            Some(on_trace),
            std::ptr::null_mut(),
        )
    };
    ffi::SQLITE_OK
}

thread_local! {
    /// Rows returned so far by each statement running on this thread. A
    /// connection runs on one thread at a time, and a statement's rows and
    /// its end are reported on the thread that steps it.
    static ROWS: RefCell<HashMap<usize, u64>> = RefCell::new(HashMap::new());
    /// When each statement running on this thread started its run: SQLite
    /// times a run in whole milliseconds on a mac, which most statements
    /// take less than.
    static STARTED: RefCell<HashMap<usize, std::time::Instant>> = RefCell::new(HashMap::new());
    /// Set while a line is being written, so a statement the log itself
    /// runs is not judged inside the judging of another.
    static WRITING: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "C" fn on_trace(
    kind: c_uint,
    _ctx: *mut c_void,
    p: *mut c_void,
    x: *mut c_void,
) -> c_int {
    // Safety: SQLite passes each event the statement it is running, and
    // `stmt` is dropped before this returns.
    let Some(stmt) = (unsafe { Stmt::of_trace(p) }) else {
        return ffi::SQLITE_OK;
    };
    // A panic must not cross into SQLite's C frames.
    let r = std::panic::catch_unwind(|| match kind {
        // A run starts with no rows. Doltlite runs statements of its own
        // whose rows SQLite reports and whose end it does not, and the next
        // statement made at the same address would take their count. A
        // trigger starting inside a run says so with a `--` comment, and
        // the run's rows go on.
        ffi::SQLITE_TRACE_STMT => {
            // Safety: for a start SQLite passes the statement's text.
            let sql = unsafe { borrowed(x as *const c_char) };
            if !sql.starts_with("--") {
                let now = std::time::Instant::now();
                ROWS.with(|rows| rows.borrow_mut().remove(&stmt.key()));
                STARTED.with(|s| s.borrow_mut().insert(stmt.key(), now));
                running::began(stmt.key(), &sql, || stmt.file(), now);
            }
        }
        ffi::SQLITE_TRACE_ROW => {
            ROWS.with(|rows| *rows.borrow_mut().entry(stmt.key()).or_default() += 1)
        }
        ffi::SQLITE_TRACE_PROFILE => {
            running::ended(stmt.key());
            // Safety: for a profile event SQLite passes a pointer to the
            // run's time in nanoseconds.
            finished(stmt, unsafe { *(x as *const i64) })
        }
        _ => {}
    });
    if r.is_err() {
        // Our bug, not the statement's: say so, and leave SQLite be.
        tracing::error!(target: TARGET, "the SQLite statement counter panicked");
    }
    ffi::SQLITE_OK
}

/// One run of `stmt` has ended: read and reset its counters, add its work
/// to this process's totals and to the count it ran inside, log it if it
/// was heavy, and record it in the census if one was asked for. A statement
/// run while a line is being written is the log's own, and counts nowhere.
fn finished(stmt: Stmt<'_>, nanos: i64) {
    if WRITING.with(Cell::get) {
        return;
    }
    let returned = ROWS
        .with(|rows| rows.borrow_mut().remove(&stmt.key()))
        .unwrap_or(0);
    let nanos = STARTED
        .with(|s| s.borrow_mut().remove(&stmt.key()))
        .map_or(nanos.max(0) as u64, |at| at.elapsed().as_nanos() as u64);
    let sql = stmt.sql();
    let (loops, set_keys) = loops_of(stmt);
    let mut work = Work {
        vm_steps: stmt.take_status(ffi::SQLITE_STMTSTATUS_VM_STEP),
        fullscan_steps: stmt.take_status(ffi::SQLITE_STMTSTATUS_FULLSCAN_STEP),
        autoindex_rows: stmt.take_status(ffi::SQLITE_STMTSTATUS_AUTOINDEX),
        sorts: stmt.take_status(ffi::SQLITE_STMTSTATUS_SORT),
        rows: returned,
        inputs: set_keys + stmt.parameter_count(),
        nanos,
    };
    // Doltlite marks some reads as writes, and the connection's count of
    // changes is then its last write's: a read counts the rows it returned.
    // So does a write that returns rows, which may end before it sets the
    // count.
    if !stmt.readonly() && !stmt.returns_rows() && judge::changes_rows(&sql) {
        work.rows = work.rows.max(stmt.changes());
    }
    let name = datalib_sql::tag::filed_under(&sql);
    let run = OneRun {
        rows: work.rows,
        vm_steps: work.vm_steps,
        nanos: work.nanos,
        loops: &loops,
    };
    totals::note(&name, &run);
    rows_read::note(returned, &name, &run);
    let census = census::dir();
    let recording = recording::any();
    if !(work.is_heavy() || census.is_some() || recording) || !judge::reads_or_writes_rows(&sql) {
        return;
    }
    let file = stmt.file();
    if let Some(dir) = census {
        census::note(dir, &sql, &file, work.fullscan_steps > 0);
    }
    if recording {
        recording::note(&sql, &file, work);
    }
    if !work.is_heavy() || judge::walks_by_design(&sql) {
        return;
    }
    let expanded = stmt.expanded_sql();
    WRITING.with(|w| w.set(true));
    say(&work, &sql, &file, &expanded, &loops);
    WRITING.with(|w| w.set(false));
}

/// Each loop of the run that just ended, as SQLite explains it (`SCAN t`,
/// `SEARCH t USING INDEX t_by_x (x=?)`), with the rows it visited, and the
/// keys its set loops visited ([`SET_FUNCTIONS`]). A set loop is known by
/// the table it reads, not by its explanation, which names an alias where
/// one is given.
fn loops_of<'cb>(stmt: Stmt<'cb>) -> (Vec<(&'cb str, u64)>, u64) {
    let mut inputs = 0;
    let loops = stmt
        .take_scans()
        .into_iter()
        .map(|scan| {
            if SET_FUNCTIONS.contains(&scan.table.as_ref()) {
                inputs += scan.visited;
            }
            (scan.explain, scan.visited)
        })
        .collect();
    (loops, inputs)
}

fn say(work: &Work, sql: &str, file: &str, expanded: &str, loops: &[(&str, u64)]) {
    let values = std::env::var_os(VALUES_ENV).is_some_and(|v| !v.is_empty());
    let shown = if values { expanded } else { sql };
    let shown: String = shown.split_whitespace().collect::<Vec<_>>().join(" ");
    let shown: String = shown.chars().take(SQL_CHARS).collect();
    let params = match params::shapes(sql, expanded) {
        Some(shapes) => params::listed(&shapes, PARAM_SHAPES),
        None => "(unread)".to_string(),
    };
    let msg = format!(
        "heavy statement: {} steps for {} rows",
        work.vm_steps, work.rows
    );
    let loops = loops_text(loops);
    tracing::warn!(
        target: TARGET,
        statement = shown.as_str(),
        file,
        params = params.as_str(),
        vm_steps = work.vm_steps,
        fullscan_steps = work.fullscan_steps,
        autoindex_rows = work.autoindex_rows,
        sorts = work.sorts,
        rows = work.rows,
        inputs = work.inputs,
        loops = loops.as_str(),
        elapsed_secs = work.nanos as f64 / 1e9,
        "{msg}"
    );
}

/// Each loop with the rows it visited, in SQLite's order: which one did
/// the walking.
fn loops_text(loops: &[(&str, u64)]) -> String {
    loops
        .iter()
        .map(|(explain, visited)| format!("{explain}: {visited}"))
        .collect::<Vec<_>>()
        .join("; ")
}
