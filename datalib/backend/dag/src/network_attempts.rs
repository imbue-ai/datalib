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
/// program and call, so a repeat updates it rather than adding one. The
/// step is part of its id: two steps of one group may be refused the same.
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
            thing: Some(step_id.to_string()),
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

/// Correct the ids an older build gave the refusals `data_root` holds
/// (`datalib_step_problems::name_the_step`). For the process that runs the
/// loop, before it starts a step: it is the files' one writer.
pub(crate) async fn name_their_steps(data_root: &Path) {
    for step_id in datalib_step_problems::step_ids(data_root) {
        let path = file_of(data_root, &step_id);
        if !path.exists() {
            continue;
        }
        match datalib_step_problems::name_the_step(&path, &step_id).await {
            Ok(0) => {}
            Ok(rows) => tracing::info!(
                step = %step_id,
                rows,
                "named the step in the ids of what its sandbox refused"
            ),
            Err(e) => tracing::error!(
                step = %step_id,
                "could not correct the ids of what this step's sandbox refused: {e:#}"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEPS: [&str; 2] = ["photos/embed", "photos/embed_images"];

    fn refused() -> Attempt {
        Attempt {
            program: "datalib-step".into(),
            pid: 1701,
            what: "file-write-data /private/cache/functions.list".into(),
        }
    }

    fn at(day: u32) -> StoredStamp {
        datalib_time::split_stamp(&format!("2371-01-{day:02}T00:00:00+00:00"))
    }

    async fn held(root: &Path) -> Vec<ProblemRow> {
        let mut rows = Vec::new();
        for step in STEPS {
            rows.extend(
                datalib_step_problems::read(&file_of(root, step))
                    .await
                    .unwrap(),
            );
        }
        rows
    }

    /// Guards the index that held one problem for two: `embed` and
    /// `embed_images` of one source, refused the same file, wrote it under
    /// one id, and the index keeps one row an id.
    #[tokio::test]
    async fn two_steps_of_a_group_refused_one_thing_have_a_problem_each() {
        let dir = tempfile::tempdir().unwrap();
        for step in STEPS {
            write(
                &file_of(dir.path(), step),
                at(1),
                vec![row_of(step, &refused())],
            )
            .await
            .unwrap();
        }
        let rows = held(dir.path()).await;
        assert_eq!(rows.len(), 2);
        assert_ne!(rows[0].problem_uuid, rows[1].problem_uuid);
    }

    /// What an older build recorded takes the ids this one gives, once,
    /// keeping when it was first seen, so the same refusal again is the
    /// same row.
    #[tokio::test]
    async fn an_older_builds_refusals_take_this_builds_ids() {
        let dir = tempfile::tempdir().unwrap();
        let older = ProblemRow::new(
            "photos",
            Stage::Run,
            Scope::Entity("process:datalib-step"),
            None,
            Severity::Error,
            Problem {
                field: Some(refused().what),
                ..Problem::record(Reason::WriteRefused, &row_of(STEPS[0], &refused()).sample)
            },
        );
        for step in STEPS {
            write(&file_of(dir.path(), step), at(1), vec![older.clone()])
                .await
                .unwrap();
        }
        name_their_steps(dir.path()).await;
        let named = held(dir.path()).await;
        for step in STEPS {
            write(
                &file_of(dir.path(), step),
                at(2),
                vec![row_of(step, &refused())],
            )
            .await
            .unwrap();
        }
        name_their_steps(dir.path()).await;
        assert_eq!(held(dir.path()).await, named);
        assert_ne!(named[0].problem_uuid, named[1].problem_uuid);
        assert_eq!(named[0].first_seen_at_utc, at(1).utc);
    }
}
