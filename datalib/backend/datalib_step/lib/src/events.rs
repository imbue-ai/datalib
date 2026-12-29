//! What this step prints on stdout, through the step protocol's own
//! [`datalib_step_protocol::Emitter`]: progress events, and the outcome
//! line with the answers the verbs collect while the step runs.

use std::path::Path;
use std::sync::{Arc, Mutex};

use datalib_etl::progress::{Progress, ProgressSink};
use datalib_step_protocol::{Event, FailureKind, LogLevel, Outcome, Output, StoreBytes};

/// What this step claims about one of its outputs: its content version
/// now.
#[derive(Debug, Clone)]
pub struct OutputClaim {
    pub path: String,
    pub version: String,
    /// Rows the output gained since the last seal, when counted.
    pub rows: Option<u64>,
}

#[derive(Clone)]
pub struct Emitter {
    out: datalib_step_protocol::Emitter,
    /// Set by a `--prepare` that cannot bring the step's store to this
    /// build's shape in place; the outcome then says `needs_rerun`.
    needs_rerun: Arc<std::sync::atomic::AtomicBool>,
    /// The files beside its inputs that this run read, for the outcome.
    read_files: Arc<Mutex<datalib_step_protocol::ReadFiles>>,
    /// Set by a `--collect` or `--compact` that shrank the step's store:
    /// its size before and after, in bytes.
    store_bytes: Arc<Mutex<Option<(u64, u64)>>>,
    /// Set by a `--check` that would run the step's params with these
    /// warnings.
    warnings: Arc<Mutex<Vec<String>>>,
}

impl Emitter {
    pub fn new(step: String) -> Self {
        Self::to_writer(step, std::io::stdout())
    }

    pub(crate) fn to_writer(step: String, out: impl std::io::Write + Send + 'static) -> Self {
        Self {
            out: datalib_step_protocol::Emitter::to_writer(step, out),
            needs_rerun: Arc::default(),
            read_files: Arc::default(),
            store_bytes: Arc::default(),
            warnings: Arc::default(),
        }
    }

    pub fn reported_needs_rerun(&self) -> bool {
        self.needs_rerun.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn needs_rerun(&self) {
        self.needs_rerun
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// `path`, under `root`, is a file no step writes that this run is about
    /// to read, or would were it there: the step runs again once it holds
    /// something else. Called after the read, it would miss an edit between.
    pub fn will_read_file(&self, root: &Path, path: &Path) -> std::io::Result<()> {
        let hash = datalib_step_protocol::file_hash(&root.join(path))?;
        let path = path.to_string_lossy().into_owned();
        self.read_files.lock().unwrap().insert(path, hash);
        Ok(())
    }

    pub fn warnings(&self, warnings: Vec<String>) {
        *self.warnings.lock().unwrap() = warnings;
    }

    pub fn store_bytes(&self, before: u64, after: u64) {
        *self.store_bytes.lock().unwrap() = Some((before, after));
    }

    // Best-effort, here and below: the runner may have gone away, and a
    // step that cannot say what it did has nothing better to do.
    pub fn event(&self, e: &Event) {
        let _ = self.out.event(e);
    }

    pub fn hint(&self, msg: String) {
        let _ = self.out.hint(msg);
    }

    /// One thing this step could not fully do; the runner keeps it in the
    /// step's `problems.sqlite`.
    pub fn problem(&self, problem: &datalib_step_protocol::Problem) {
        let _ = self.out.problem(problem);
    }

    /// A file this step's runs read, for the runner to put in place
    /// before each; from `--prepare` alone.
    pub fn needs_file(&self, pin: &datalib_runtime::models::PinnedModel) -> std::io::Result<()> {
        self.out.needs_file(&datalib_step_protocol::NeededFile {
            from: datalib_step_protocol::FileSource::Huggingface,
            repo: pin.repo.to_string(),
            revision: pin.revision.to_string(),
            file: pin.file.to_string(),
            sha256: pin.sha256.to_string(),
        })
    }

    /// What this run checked again, so a problem it did not find again goes.
    pub fn covered(&self, covered: &datalib_step_protocol::Covered) {
        let _ = self.out.covered(covered);
    }

    /// The final stdout line. `failure` classifies a non-zero exit.
    pub fn outcome(&self, outputs: &[OutputClaim], failure: Option<FailureKind>) {
        let outcome = Outcome {
            outputs: outputs
                .iter()
                .map(|o| Output {
                    path: o.path.clone(),
                    version: Some(o.version.clone()),
                    rows: o.rows,
                })
                .collect(),
            read_files: self.read_files.lock().unwrap().clone(),
            needs_rerun: self.needs_rerun.load(std::sync::atomic::Ordering::SeqCst),
            store_bytes: self
                .store_bytes
                .lock()
                .unwrap()
                .map(|(before, after)| StoreBytes { before, after }),
            warnings: self.warnings.lock().unwrap().clone(),
            failure,
        };
        let _ = self.out.outcome(&outcome);
    }

    /// Say whether this step's output may be read while it is being
    /// written. The runner uses it to decide whether a checkpoint may
    /// dispatch a consumer early.
    pub fn declare_streams_output(&self, streams_output: bool) {
        let _ = self.out.capabilities(streams_output, this_build());
    }

    /// Say which commit this program was built from, which the run store
    /// records for the process. Streams nothing until a step says it does.
    pub fn declare_version(&self) {
        self.declare_streams_output(false);
    }

    pub fn progress(&self) -> Progress {
        Progress::new(Arc::new(EmitterSink {
            out: self.out.clone(),
        }))
    }
}

/// This build's commit, when the build knows it.
fn this_build() -> Option<String> {
    datalib_runtime::build_id::git_hash()
}

/// [`ProgressSink`] impl over the protocol's emitter.
struct EmitterSink {
    out: datalib_step_protocol::Emitter,
}

impl ProgressSink for EmitterSink {
    fn set_length(&self, total: Option<u64>) {
        let _ = self.out.progress_length(total);
    }
    fn inc(&self, delta: u64) {
        let _ = self.out.progress_inc(delta);
    }
    fn set_message(&self, msg: &str) {
        let _ = self.out.progress_message(msg);
    }
    fn checkpoint(&self, version: &str) {
        let _ = self.out.checkpoint(version, None);
    }
    fn checkpoint_rows(&self, version: &str, rows: u64) {
        let _ = self.out.checkpoint(version, Some(rows));
    }
    fn metric(&self, name: &str, labels: &[(&str, &str)], value: i64) {
        let _ = self.out.metric(name, labels, value);
    }
    fn finish(&self, msg: &str) {
        let _ = self.out.event(&Event::Log {
            level: LogLevel::Info,
            msg: format!("finish: {msg}"),
            ts: None,
            target: Some("datalib_step::progress".into()),
            thread: None,
            fields: None,
        });
    }
}
