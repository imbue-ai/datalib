//! The runner's writer of a step's `problems.sqlite`, for a step that
//! sends `problem` and `covered` events instead of writing the file
//! itself (`docs/dev/step_protocol.md` §"Problems"). Problems are written
//! in batches as they arrive, so a reader sees them while the step runs,
//! and cleared once the step has ended.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use datalib_step_problems::{Ended, StepFile};
use datalib_step_protocol::env::DATALIB_DAG_NOW;
use datalib_step_protocol::{Covered, Problem};

use crate::events::{Event, EventSink, LogLevel};

/// A lull this long writes what is waiting, so a problem shows while its
/// step goes quiet.
pub(crate) const FLUSH_AFTER: Duration = Duration::from_secs(1);
const BATCH: usize = 200;

pub(crate) struct Relay {
    data_root: PathBuf,
    step_id: String,
    /// The step's group: the source its problems are about.
    source_id: String,
    now: datalib_time::StoredStamp,
    file: Option<StepFile>,
    pending: Vec<Problem>,
    covered: Vec<Covered>,
    /// Whether the step sent any problem event this run: a step that sent
    /// none writes its own file, or keeps none, and is left alone.
    spoke: bool,
    /// A batch this run could not write: its problems are not in the
    /// file, so nothing may be cleared as not found again.
    lost: bool,
    sink: Arc<dyn EventSink>,
}

/// The run's pinned now, which every problem row of the run is stamped
/// with.
pub(crate) fn run_now(extra_env: &BTreeMap<String, String>) -> datalib_time::StoredStamp {
    extra_env
        .get(DATALIB_DAG_NOW)
        .map(|s| datalib_time::split_stamp(s))
        .unwrap_or_else(|| {
            datalib_time::split_stamp(&datalib_time::IsoOffsetTimestamp::now_local().to_string())
        })
}

impl Relay {
    pub(crate) fn new(
        data_root: PathBuf,
        step_id: &str,
        extra_env: &BTreeMap<String, String>,
        sink: Arc<dyn EventSink>,
    ) -> Self {
        let now = run_now(extra_env);
        Relay {
            data_root,
            step_id: step_id.to_string(),
            source_id: step_id
                .rsplit_once('/')
                .map_or(step_id, |(group, _)| group)
                .to_string(),
            now,
            file: None,
            pending: Vec::new(),
            covered: Vec::new(),
            spoke: false,
            lost: false,
            sink,
        }
    }

    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(crate) async fn take_problem(&mut self, problem: Problem) {
        self.spoke = true;
        self.pending.push(problem);
        if self.pending.len() >= BATCH {
            self.flush().await;
        }
    }

    pub(crate) fn take_covered(&mut self, covered: Covered) {
        self.spoke = true;
        self.covered.push(covered);
    }

    /// Write what is waiting. A file that will not take it is said in the
    /// step's log; the step goes on.
    pub(crate) async fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let source_id = self.source_id.clone();
        let batch: Vec<_> = std::mem::take(&mut self.pending)
            .into_iter()
            .map(|p| datalib_step_problems::row_of(p, &source_id))
            .collect();
        let n = batch.len();
        if let Err(e) = self.write(batch).await {
            self.lost = true;
            self.say(format!(
                "could not record {n} problem(s) in {}: {e:#}",
                datalib_step_problems::file_of(&self.data_root, &self.step_id).display()
            ));
        }
    }

    async fn write(&mut self, batch: Vec<datalib_problems::ProblemRow>) -> anyhow::Result<()> {
        if self.file.is_none() {
            self.file =
                Some(StepFile::open(&self.data_root, &self.step_id, self.now.clone()).await?);
        }
        self.file
            .as_mut()
            .expect("opened above")
            .record(batch)
            .await
    }

    /// End the run: write what is waiting, then clear what it covered and
    /// did not find again. `None` when it is not known how the step
    /// ended, which clears nothing.
    pub(crate) async fn finish(mut self, ended: Option<Ended>) {
        if !self.spoke {
            return;
        }
        self.flush().await;
        if self.file.is_none() {
            if let Err(e) = self.write(Vec::new()).await {
                self.say(format!("could not open the problems file: {e:#}"));
                return;
            }
        }
        let file = self.file.take().expect("opened above");
        let covered = match ended {
            Some(_) if !self.lost => std::mem::take(&mut self.covered),
            _ => Vec::new(),
        };
        if let Err(e) = file.finish(&covered, ended.unwrap_or(Ended::Short)).await {
            self.say(format!("could not clear the problems file: {e:#}"));
        }
    }

    fn say(&self, msg: String) {
        self.sink.emit(&Event::Log {
            step: self.step_id.clone(),
            level: LogLevel::Error,
            msg,
            ts: None,
            stream: None,
            target: Some("datalib_dag::problems_relay".into()),
            thread: None,
            fields: None,
        });
    }
}
