// One row per process that took part: the runner, each attempt of each
// invocation of a step, a launch of the app's server, an applet
// it started, or a page of the app open in a browser tab (the server
// records the last two). What a line's file and line number are
// relative to lives here, once, rather than on every line — and so do
// how a process ended and the most memory it held.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, PortableTable)]
#[portable_table(table = "processes", primary_key = "process_id")]
pub struct ProcessRow {
    /// A UUID: minted by the process itself when it opens the store, by
    /// the runner for a step it spawns, or by a page for itself.
    #[col(sql = "TEXT")]
    pub process_id: String,
    /// A [`super::Process`] word: which program this was.
    #[col(sql = "TEXT")]
    pub process: String,
    /// The busy period an older build filed the process under; `None`
    /// for every process this build records.
    #[col(sql = "TEXT")]
    pub run_id: Option<String>,
    /// For a step's process: which step, and which attempt of it.
    #[col(sql = "TEXT")]
    pub step: Option<String>,
    #[col(sql = "INTEGER")]
    pub attempt: Option<i64>,
    /// UTC.
    #[col(sql = "TEXT")]
    pub started_at_utc: String,
    /// UTC; `None` while the process is going, or if it died without
    /// anyone recording the end.
    #[col(sql = "TEXT")]
    pub finished_at_utc: Option<String>,
    /// How it ended, when something watched it end: the runner records
    /// each step's. `exit_code` when the process exited on its own;
    /// `signal` when a signal ended it; neither for a process that
    /// records itself, which cannot see its own end.
    #[col(sql = "INTEGER")]
    pub exit_code: Option<i64>,
    #[col(sql = "INTEGER")]
    pub signal: Option<i64>,
    /// The process's own offset when it stamped the above (`+02:00`).
    #[col(sql = "TEXT")]
    pub tz_offset: Option<String>,
    /// The commit the process was built from (`datalib_runs::git_hash`),
    /// when known: a step's is the runner's when it runs the built-in
    /// step program, and nothing for a custom command.
    #[col(sql = "TEXT")]
    pub git_hash: Option<String>,
    /// For an applet's process: which applet, by its config id.
    #[col(sql = "TEXT")]
    pub applet: Option<String>,
    /// The most resident memory the process and everything below it
    /// held, in bytes, as whoever watched it measured: the runner for a
    /// step's attempt, the server for an applet. `None` for a process
    /// nobody measured.
    #[col(sql = "INTEGER")]
    pub peak_rss_bytes: Option<i64>,
    /// For a step's process: the invocation it is an attempt of.
    #[col(sql = "TEXT")]
    pub invocation_id: Option<String>,
}
