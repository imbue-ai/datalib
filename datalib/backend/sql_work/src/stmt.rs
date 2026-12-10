//! The statement SQLite reports to the trace callback, and every C call
//! that reads it. The callback is the one place a statement can be held,
//! so a [`Stmt`] cannot outlive it, and each method here is safe on that
//! promise alone.

use std::borrow::Cow;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::marker::PhantomData;
use std::ptr::NonNull;

use libsqlite3_sys as ffi;

/// A statement SQLite has passed the trace callback, valid until the
/// callback returns (`'cb`).
#[derive(Clone, Copy)]
pub(crate) struct Stmt<'cb> {
    ptr: NonNull<ffi::sqlite3_stmt>,
    callback: PhantomData<&'cb ()>,
}

/// One loop of a statement's last run, as SQLite explains it.
pub(crate) struct Scan<'cb> {
    pub explain: &'cb str,
    /// The table or index the loop read; empty for one that reads none.
    pub table: Cow<'cb, str>,
    pub visited: u64,
}

impl<'cb> Stmt<'cb> {
    /// # Safety
    /// `ptr` is a statement SQLite passed the trace callback that is
    /// running, and the result is not kept past that callback's return.
    pub(crate) unsafe fn of_trace(ptr: *mut c_void) -> Option<Self> {
        NonNull::new(ptr.cast()).map(|ptr| Stmt {
            ptr,
            callback: PhantomData,
        })
    }

    /// The statement's address: the same for each event of one run.
    pub(crate) fn key(self) -> usize {
        self.ptr.as_ptr() as usize
    }

    fn raw(self) -> *mut ffi::sqlite3_stmt {
        self.ptr.as_ptr()
    }

    fn db(self) -> *mut ffi::sqlite3 {
        // Safety: the statement is live (`of_trace`).
        unsafe { ffi::sqlite3_db_handle(self.raw()) }
    }

    /// The counter `op`, which starts again from 0.
    pub(crate) fn take_status(self, op: c_int) -> u64 {
        // Safety: the statement is live.
        let n = unsafe { ffi::sqlite3_stmt_status(self.raw(), op, 1) };
        u64::try_from(n).unwrap_or(0)
    }

    pub(crate) fn sql(self) -> Cow<'cb, str> {
        // Safety: the statement is live, and its text lives as long.
        unsafe { borrowed(ffi::sqlite3_sql(self.raw())) }
    }

    /// The text with each parameter's value in place.
    pub(crate) fn expanded_sql(self) -> String {
        // Safety: the statement is live; the copy is SQLite's to free.
        unsafe {
            let p = ffi::sqlite3_expanded_sql(self.raw());
            let text = borrowed(p).into_owned();
            ffi::sqlite3_free(p.cast());
            text
        }
    }

    /// The values bound to it; a parameter written twice (`?1 … ?1`) is one.
    pub(crate) fn parameter_count(self) -> u64 {
        // Safety: the statement is live.
        u64::try_from(unsafe { ffi::sqlite3_bind_parameter_count(self.raw()) }).unwrap_or(0)
    }

    /// Whether the statement answers rows: a read, or a write with
    /// `RETURNING`.
    pub(crate) fn returns_rows(self) -> bool {
        // Safety: the statement is live.
        unsafe { ffi::sqlite3_column_count(self.raw()) > 0 }
    }

    pub(crate) fn readonly(self) -> bool {
        // Safety: the statement is live.
        unsafe { ffi::sqlite3_stmt_readonly(self.raw()) != 0 }
    }

    /// The rows the connection's last write changed.
    pub(crate) fn changes(self) -> u64 {
        // Safety: the statement's connection is live while it is.
        u64::try_from(unsafe { ffi::sqlite3_changes64(self.db()) }).unwrap_or(0)
    }

    /// The file of the connection's `main` database.
    pub(crate) fn file(self) -> String {
        // Safety: the connection is live; its file name lives as long.
        unsafe { borrowed(ffi::sqlite3_db_filename(self.db(), c"main".as_ptr())) }.into_owned()
    }

    /// Each loop of the run that just ended, in SQLite's order; then the
    /// counters start again for the statement's next run.
    pub(crate) fn take_scans(self) -> Vec<Scan<'cb>> {
        let mut scans = Vec::new();
        for idx in 0.. {
            let Some(visited) = self.scan_value::<i64>(idx, ffi::SQLITE_SCANSTAT_NVISIT) else {
                break;
            };
            let explain = self
                .scan_value::<*const c_char>(idx, ffi::SQLITE_SCANSTAT_EXPLAIN)
                .filter(|p| !p.is_null());
            let Some(explain) = explain else { continue };
            let table = self
                .scan_value::<*const c_char>(idx, ffi::SQLITE_SCANSTAT_NAME)
                .unwrap_or(std::ptr::null());
            // Safety, for both: SQLite's own NUL-terminated text (or null,
            // for the table of a loop that reads none), alive with the
            // statement.
            let explain = unsafe { CStr::from_ptr(explain) }.to_str().unwrap_or("?");
            let table = unsafe { borrowed(table) };
            scans.push(Scan {
                explain,
                table,
                visited: u64::try_from(visited).unwrap_or(0),
            });
        }
        // Safety: the statement is live.
        unsafe { ffi::sqlite3_stmt_scanstatus_reset(self.raw()) };
        scans
    }

    /// What `op` reports of loop `idx`, which SQLite writes as a `T`;
    /// `None` past the last loop.
    fn scan_value<T: ScanOut>(self, idx: c_int, op: c_int) -> Option<T> {
        let mut out = T::EMPTY;
        // Safety: the statement is live, and `T` is the type `op` writes
        // (`ScanOut`).
        let rc = unsafe {
            ffi::sqlite3_stmt_scanstatus_v2(
                self.raw(),
                idx,
                op,
                0,
                (&mut out as *mut T).cast::<c_void>(),
            )
        };
        (rc == 0).then_some(out)
    }
}

/// A type `sqlite3_stmt_scanstatus_v2` writes: an `sqlite3_int64` for
/// the counts, a `const char *` for the names.
trait ScanOut: Copy {
    const EMPTY: Self;
}

impl ScanOut for i64 {
    const EMPTY: Self = 0;
}

impl ScanOut for *const c_char {
    const EMPTY: Self = std::ptr::null();
}

/// A C string SQLite owns, borrowed when it is UTF-8; empty for a null
/// pointer.
///
/// # Safety
/// `p` is null or NUL-terminated, and alive while the result is.
pub(crate) unsafe fn borrowed<'s>(p: *const c_char) -> Cow<'s, str> {
    if p.is_null() {
        return "".into();
    }
    // Safety: as the caller promises.
    unsafe { CStr::from_ptr(p) }.to_string_lossy()
}
