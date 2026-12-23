//! What the runner does with each thing a step tried and its sandbox
//! refused (`datalib_step_sandbox::Attempt`): a socket, or on a mac a
//! write outside its library or a read of the server's token. An error
//! line in the step's log, and an error row in `sandbox.sqlite` in the
//! step's folder, which the index files as a problem of the step beside
//! those the step found itself. The runner never clears those rows; a
//! person mutes what they have seen.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use datalib_problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_step_problems::{StepFile, SANDBOX_FILE_NAME};
use datalib_step_sandbox::{Attempt, Refused};
use datalib_time::StoredStamp;
use tokio::sync::mpsc;

use crate::events::{Event, EventSink, LogLevel};

pub(crate) fn file_of(data_root: &Path, step_id: &str) -> PathBuf {
    data_root.join(step_id).join(SANDBOX_FILE_NAME)
}

/// The row an attempt by a process of `step_id` makes. One row per
/// program and call, so a repeat updates it rather than adding one.
pub(crate) fn row_of(step_id: &str, attempt: &Attempt) -> ProblemRow {
    let source_id = step_id.rsplit_once('/').map_or(step_id, |(group, _)| group);
    let scope = format!("{}{}", datalib_problems::PROCESS_PREFIX, attempt.program);
    ProblemRow::new(
        source_id,
        Stage::Run,
        Scope::Entity(&scope),
        None,
        Severity::Error,
        Problem {
            reason: match attempt.refused() {
                Refused::Network => Reason::NetworkRefused,
                Refused::Write => Reason::WriteRefused,
                Refused::Read => Reason::ReadRefused,
            },
            field: Some(attempt.what.clone()),
            path: None,
            rule: None,
            sample: datalib_problems::sample_of(&format!("{} (pid {})", attempt.what, attempt.pid)),
            thing: None,
        },
    )
}

/// Start recording the attempts of one run of `step_id`. The returned
/// function is what the sandbox calls; the recording ends once the
/// sandbox drops it.
pub(crate) fn record(
    data_root: PathBuf,
    step_id: String,
    now: StoredStamp,
    sink: Arc<dyn EventSink>,
) -> impl Fn(Attempt) + Send + Sync + 'static {
    let (tx, mut rx) = mpsc::unbounded_channel::<Attempt>();
    tokio::spawn(async move {
        while let Some(first) = rx.recv().await {
            let mut batch = vec![first];
            while let Ok(more) = rx.try_recv() {
                batch.push(more);
            }
            for a in &batch {
                say(
                    &sink,
                    &step_id,
                    format!(
                        "the sandbox refused {} (pid {}) {}: {}",
                        a.program,
                        a.pid,
                        a.what,
                        match a.refused() {
                            Refused::Network => "this step may not reach the network",
                            Refused::Write => "this step may not write there",
                            Refused::Read => "this step may not read that",
                        }
                    ),
                );
            }
            let rows = batch.iter().map(|a| row_of(&step_id, a)).collect();
            let path = file_of(&data_root, &step_id);
            if let Err(e) = write(&path, now.clone(), rows).await {
                say(
                    &sink,
                    &step_id,
                    format!(
                        "could not record {} refused attempt(s) in {}: {e:#}",
                        batch.len(),
                        path.display()
                    ),
                );
            }
        }
    });
    move |attempt| {
        let _ = tx.send(attempt);
    }
}

/// Opened and closed for each batch: attempts are rare, and the file
/// then has no writer between them.
async fn write(path: &Path, now: StoredStamp, rows: Vec<ProblemRow>) -> anyhow::Result<()> {
    let mut file = StepFile::open_file(path, now).await?;
    let recorded = file.record(rows).await;
    file.close().await;
    recorded
}

fn say(sink: &Arc<dyn EventSink>, step_id: &str, msg: String) {
    sink.emit(&Event::Log {
        step: step_id.to_string(),
        level: LogLevel::Error,
        msg,
        ts: None,
        stream: None,
        target: Some("datalib_dag::network_attempts".into()),
        thread: None,
        fields: None,
    });
}
