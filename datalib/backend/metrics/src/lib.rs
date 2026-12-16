//! The metric names a step reports and the server reads back by name.
//!
//! Names follow Prometheus's conventions, because `GET /metrics` serves
//! them as they are: a running total ends in `_total` (a counter), and
//! anything that can go down does not (a gauge); a unit is the suffix
//! before it (`_bytes`, `_seconds`). The export reads a series' type off
//! its name, so the suffix is the contract.
//!
//! A metric whose only reader is a person looking at the sync dashboard
//! needs no name here — it charts whatever series it is handed.
//! A name belongs here once a *column* is keyed on it, because then
//! the reporter and the reader have to spell it the same way and
//! nothing else makes them.

/// Documents the source's render store holds, whole store, as of the
/// moment it was last reported — not the count this run wrote. The
/// Manage screen's Documents column.
///
/// Reported by every render step, including the ones whose provider
/// renders nothing: a zero there is the true answer, and a missing
/// series means "never counted", which the column draws as blank.
pub const DOCUMENTS: &str = "documents";

/// What those documents count between them — messages, readings,
/// events; each document's `item_count`, summed. Reported beside
/// [`DOCUMENTS`], by the same steps, at the same moments. The Manage
/// screen's Items column, and its sparkline.
pub const ITEMS: &str = "items";

/// Work still ahead of a step: a gauge. A step reports its own; the
/// runner keeps one more per producer, `queued{from=<producer>}`, for
/// the seals the step has not read. The Manage screen's Queue column
/// sums them.
pub const QUEUED: &str = "queued";

/// What a step's own [`QUEUED`] still held when it last ended short of
/// done — stopped, failed, given up: work it saw waiting and did not get
/// done, which the next sync starts on. A gauge the runner writes as the
/// step ends, zero when it succeeded, so the next run that invokes the
/// step replaces it; the runner sets `queued` itself to zero then, since a step that has ended
/// has nothing ahead of it in that run. The Manage screen's "owed".
pub const OWED: &str = "owed";

/// What a step's own progress bar has counted done: a running total.
/// With the step's own [`QUEUED`], it is how fast that queue is worked
/// off.
pub const DONE: &str = "done_total";

/// Checkpoints a step has sealed this run: a running total the runner
/// keeps from the step's `checkpoint` events.
pub const CHECKPOINTS: &str = "checkpoints_total";

/// The rows the runner has taken off a `queued{from=<producer>}` queue
/// as the step read them: a running total, one per producer, with the
/// same label. A queue one process of the step empties all at once
/// falls in a sawtooth, which a sampled gauge can miss the bottom of; a
/// total that only grows loses nothing to sampling, and is what the ETA
/// column reads the pace off.
pub const DEQUEUED: &str = "dequeued_total";

/// The rows of one producer's output that a consumer's running process
/// has read so far, labelled `from=<producer>` like the queue it drains:
/// a gauge, since each process starts again from zero. A consumer that
/// reads a large seal in one long process reports it as it goes, and the
/// runner counts it against `queued{from=…}` and into [`DEQUEUED`], so
/// the queue falls and the ETA has a pace while the process runs.
pub const READ: &str = "read";

/// Work still ahead of a step's running process, in bytes of document
/// text: a gauge the step reports itself, beside [`DONE_BYTES`]. A step
/// that reports it has its Queue and ETA cells drawn from the two while
/// it runs, in place of every [`QUEUED`] series: a document's size says
/// how long it takes far better than a count of documents, which can be
/// one message or a coding session of thousands. The runner keeps none,
/// since it reads no store.
pub const QUEUED_BYTES: &str = "queued_bytes";

/// What a running process has taken off its [`QUEUED_BYTES`]: a running
/// total, which the ETA reads the pace off.
pub const DONE_BYTES: &str = "done_bytes_total";

/// How many invocations of a step failed, for the requests its latest
/// invocation served, before that one: a gauge the runner reports as each
/// invocation ends, zero included, so the next replaces it. A request
/// reports only the last invocation's outcome, so this is where an
/// earlier failure stays visible; the Manage screen counts each one as a
/// warning on the step's row. The value is what older builds' rows hold,
/// so it stays.
pub const FAILED_PROCESSES: &str = "failed_passes";

/// What an `embed` step's Modal Sandboxes have cost this run, in
/// millionths of a dollar at Modal's list price, by `gpu`: a running total
/// the step estimates as each Sandbox ends. The Manage screen's Modal
/// spend column sums it over runs.
pub const MODAL_COST: &str = "modal_cost_estimate_micro_usd_total";

/// The Modal Sandboxes an `embed` step has started this run, by `gpu`:
/// a running total, beside [`MODAL_COST`] in the spend column's hover.
pub const MODAL_SANDBOXES: &str = "modal_sandboxes_total";

/// The seconds those Sandboxes lived, by `gpu`: a running total.
pub const MODAL_SANDBOX_SECONDS: &str = "modal_sandbox_seconds_total";

/// How often each SQL statement ran, by the name it carries (`sql`): a
/// running total. Every step reports its statements' as it ends; the
/// server serves its own and its applets' as `datalib_sql_*`.
pub const SQL_RUNS: &str = "sql_runs_total";

/// The rows each statement returned, or for a write the rows it changed.
pub const SQL_ROWS: &str = "sql_rows_total";

/// The rows each statement's loops visited to find what it answered.
pub const SQL_ROWS_SCANNED: &str = "sql_rows_scanned_total";

/// The time each statement took, in microseconds: a metric's value is a
/// whole number, and most statements take less than a millisecond.
pub const SQL_MICROSECONDS: &str = "sql_microseconds_total";

/// The rows one loop of a statement visited, by the statement (`sql`) and
/// the loop as SQLite explains it (`loop`: `SEARCH t USING INDEX t_by_x
/// (x=?)`), which names the index it read.
pub const SQL_LOOP_ROWS_SCANNED: &str = "sql_loop_rows_scanned_total";

/// The series a step reports once, as it ends: what its statements did.
/// Its invocation's metric row is all there is of one, so the run store
/// keeps no samples of them, and the sync dashboard, which charts samples,
/// draws none.
pub const REPORTED_AT_END: [&str; 5] = [
    SQL_RUNS,
    SQL_ROWS,
    SQL_ROWS_SCANNED,
    SQL_MICROSECONDS,
    SQL_LOOP_ROWS_SCANNED,
];

/// Whether the run store keeps samples of a series beside its newest value.
pub fn is_sampled(name: &str) -> bool {
    !REPORTED_AT_END.contains(&name)
}

/// Whether a series is a running total — a counter — by the naming rule
/// above. `GET /metrics` types a series by this, and the runner warns
/// when one goes down within a step's attempt.
pub fn is_counter(name: &str) -> bool {
    name.ends_with("_total")
}
