//! The uniform per-step event stream: progress, logs, and lifecycle.

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::run_state::RunState;
use crate::step::{FailureKind, StepId, StepSpec};

/// One event on the stream. `step` tags every event so the one stream
/// the runner merges every step's events into stays attributable.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// First event of a run: every step, in topological order. Lets
    /// a consumer render the full task board (with pending cells)
    /// before anything has started.
    RunPlan {
        steps: Vec<PlannedStep>,
    },
    /// The loop started an invocation of this step: one process, its
    /// retries included, and what it was started for and with. Comes
    /// before the invocation's first `StepStart`.
    InvocationStart {
        step: StepId,
        invocation: String,
        /// The `[[groups]]` entry the step is filed under.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group: Option<String>,
        /// The verb appended to its command, for one a job started.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        verb: Option<datalib_config::Verb>,
        /// The open requests it serves, or the one job that started it.
        requests: Vec<String>,
        /// The `DATALIB_DAG_NOW` it is handed.
        now: String,
        fingerprint: String,
        /// Input path → the version it is started against
        /// (`DATALIB_READS`).
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        reads: BTreeMap<String, String>,
    },
    /// The invocation's process is over, and this is how it ended. A
    /// streaming step goes on in its next invocation.
    InvocationEnd {
        step: StepId,
        invocation: String,
        status: RunState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signal: Option<i32>,
        attempts: u32,
    },
    /// The scheduler decided to run this step.
    StepStart {
        step: StepId,
        attempt: u32,
    },
    /// One process of a streaming consumer ended, and this is how, but the
    /// step is not over: its last process is still to come, so its state
    /// stays where it was. A process that failed says so here, so the run
    /// store keeps the failure even when the next process succeeds.
    PassEnd {
        step: StepId,
        status: RunState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signal: Option<i32>,
    },
    /// Terminal state for the step this run.
    StepFinish {
        step: StepId,
        status: RunState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        /// How the attempt's process ended, when it was one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signal: Option<i32>,
    },
    /// What this step's *sink* can do, reported once as it starts.
    ///
    /// Separate from [`Event::Checkpoint`], and deliberately: a step may
    /// seal for durability — so a killed run keeps what it had — without
    /// its output being safe to read while it is still being written.
    /// Those are different claims, and collapsing them would let a
    /// consumer read a sink that cannot be read.
    ///
    /// Reported by the step rather than probed. The alternative was
    /// running each step's command a second time with a `--capabilities`
    /// flag, which for a third-party step that ignores unknown flags
    /// would start the real work. A step is already going to run; it can
    /// say this as it starts.
    Capabilities {
        step: StepId,
        /// P2 in `datalib/backend/dag/README.md` § "What a sink owes its consumers":
        /// may a consumer read this output while it is being written?
        #[serde(default)]
        streams_output: bool,
        /// The commit the step's program was built from, which the run
        /// store records for the attempt's process: what a structured log
        /// line's file and line are relative to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
    },
    /// A step sealed part of its output and is still running.
    ///
    /// `version` is the same kind of string the terminal `outcome` reports —
    /// a content version the step reports — so a consumer comparing them
    /// needs no new vocabulary. There is no `path`: a step has exactly one
    /// output, and its id *is* that path.
    ///
    /// **A checkpoint is a hint, never an obligation.** A consumer that
    /// ignores every one of them runs once at the end and is
    /// correct, just later. That is what keeps a dropped notification a
    /// performance question rather than a correctness one, and it is worth
    /// protecting: the moment something *needs* these to be right, we have
    /// built Kafka's worst failure mode into our own storage engine.
    Checkpoint {
        step: StepId,
        version: String,
        /// How many rows this seal added over the one before it. The
        /// runner sums these per consumer into its `queued` metric, so a
        /// step that knows the number should say it; one that does not
        /// leaves it out and its consumers' queue reads as unknown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rows: Option<u64>,
    },
    /// The current value of one of the step's metrics: rows written,
    /// requests made, items still queued. Always an absolute value — the
    /// store coalesces to the newest, and a dropped delta would be lost
    /// work while a dropped position is nothing. A value that goes down
    /// is simply a gauge; nothing on the wire distinguishes the two.
    Metric {
        step: StepId,
        name: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        labels: BTreeMap<String, String>,
        value: i64,
    },
    /// Total expected work units, if known (`None` → indeterminate).
    /// Sugar for a step that counts one thing: the runner turns this and
    /// [`Event::ProgressInc`] into the `done_total` and `queued` metrics.
    ProgressLength {
        step: StepId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total: Option<u64>,
    },
    ProgressInc {
        step: StepId,
        delta: u64,
    },
    ProgressMessage {
        step: StepId,
        msg: String,
    },
    /// One log line. A line that arrived as structured tracing output
    /// is unwrapped here: `msg` is its message, `target`, `thread` and
    /// `ts` its own, and `fields` whatever else it carried — so no reader
    /// has to parse a JSON envelope out of a string a second time. A
    /// plain line has only `msg` and `stream`.
    Log {
        step: StepId,
        level: LogLevel,
        msg: String,
        /// The line's own timestamp, when it carried one. The sink stamps
        /// arrival time on every event regardless; this is the more
        /// accurate of the two for a line the step wrote itself.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ts: Option<String>,
        /// Which pipe of the subprocess it came from; `None` for a line
        /// the runner itself wrote.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stream: Option<Stream>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fields: Option<serde_json::Map<String, serde_json::Value>>,
    },
    /// Actionable remediation text for a failure (e.g. the latchkey
    /// re-auth walkthrough on a 401/403). Distinct from `Log` so a UI
    /// can surface it prominently instead of burying it in the log.
    Hint {
        step: StepId,
        msg: String,
    },
    /// One terminal event per run, emitted by the scheduler after
    /// every step has a status: the whole run report, machine
    /// readable. This replaces the old `sync_summary_*.json` file —
    /// callers that want a persisted record tee the stream.
    RunSummary {
        steps: Vec<StepSummary>,
    },
}

impl Event {
    /// The event a step's stdout line reported, filed under `step`, the
    /// step's real id: the `step` the line named is not read.
    pub fn from_step(step: &str, event: datalib_step_protocol::Event) -> Event {
        use datalib_step_protocol::Event as Wire;
        let step = step.to_string();
        match event {
            Wire::Metric {
                name,
                labels,
                value,
            } => Event::Metric {
                step,
                name,
                labels,
                value,
            },
            Wire::ProgressLength { total } => Event::ProgressLength { step, total },
            Wire::ProgressInc { delta } => Event::ProgressInc { step, delta },
            Wire::ProgressMessage { msg } => Event::ProgressMessage { step, msg },
            Wire::Log {
                level,
                msg,
                ts,
                target,
                thread,
                fields,
            } => Event::Log {
                step,
                level,
                msg,
                ts,
                stream: None,
                target,
                thread,
                fields,
            },
            Wire::Hint { msg } => Event::Hint { step, msg },
            Wire::Checkpoint { version, rows } => Event::Checkpoint {
                step,
                version,
                rows,
            },
            Wire::Capabilities {
                streams_output,
                version,
            } => Event::Capabilities {
                step,
                streams_output,
                version,
            },
        }
    }
}

/// Per-step entry in [`Event::RunPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedStep {
    pub step: StepId,
    /// The `[[groups]]` entry the step is filed under; `None` for a
    /// custom step outside any group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

impl PlannedStep {
    pub fn of(spec: &StepSpec) -> Self {
        Self {
            step: spec.id.clone(),
            group: spec.group.clone(),
        }
    }
}

/// Per-step entry in [`Event::RunSummary`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepSummary {
    pub step: StepId,
    pub status: RunState,
    /// Set when `status` is [`RunState::Failed`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<FailureKind>,
    /// Invocations this run (0 when skipped/blocked).
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Processes of this step that failed and were started again because
    /// what the step reads moved; `status` is the last process's.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub failed_passes: u32,
    pub outputs: Vec<OutputSummary>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutputSummary {
    pub path: String,
    pub version: String,
    pub changed: bool,
}

/// The vocabularies the run store keeps, named once, in the schema crate.
pub use app_schema::runs::{LogLevel, Stream};

/// Where events go. Object-safe so the runner can send each event to
/// several sinks through [`FanOutSink`]: the run store, an NDJSON stream,
/// a test's recorder.
pub trait EventSink: Send + Sync {
    fn emit(&self, event: &Event);
}

/// Discards everything.
pub struct NoopSink;
impl EventSink for NoopSink {
    fn emit(&self, _event: &Event) {}
}

/// One emitted line: the event, plus the wall-clock instant the sink saw it.
#[derive(Serialize)]
struct Stamped<'a> {
    ts: String,
    #[serde(flatten)]
    event: &'a Event,
}

/// Serializes each event as one JSON line. This is both the on-disk
/// log format and the wire format a subprocess step writes on stdout.
pub struct NdjsonSink<W: Write + Send> {
    w: Mutex<W>,
}

impl<W: Write + Send> NdjsonSink<W> {
    pub fn new(w: W) -> Self {
        Self { w: Mutex::new(w) }
    }
}

impl<W: Write + Send> EventSink for NdjsonSink<W> {
    fn emit(&self, event: &Event) {
        let stamped = Stamped {
            ts: datalib_time::IsoOffsetTimestamp::now_local().to_rfc3339(),
            event,
        };
        let mut w = self.w.lock().unwrap();
        // Best-effort: progress is observability, never load-bearing.
        if serde_json::to_writer(&mut *w, &stamped).is_ok() {
            let _ = w.write_all(b"\n");
            let _ = w.flush();
        }
    }
}

/// Fan one emission out to several sinks.
pub struct FanOutSink(pub Vec<Arc<dyn EventSink>>);
impl EventSink for FanOutSink {
    fn emit(&self, event: &Event) {
        for s in &self.0 {
            s.emit(event);
        }
    }
}

/// The handle a step body holds: an [`EventSink`] pre-tagged with the
/// step's id. Mirrors `datalib_etl::progress::Progress`, so
/// bridging the existing `ProgressSink` plumbing onto this is a thin
/// adapter.
#[derive(Clone)]
pub struct StepProgress {
    step: StepId,
    sink: Arc<dyn EventSink>,
}

impl StepProgress {
    pub fn new(step: StepId, sink: Arc<dyn EventSink>) -> Self {
        Self { step, sink }
    }
    pub fn noop(step: StepId) -> Self {
        Self::new(step, Arc::new(NoopSink))
    }
    pub fn set_length(&self, total: Option<u64>) {
        self.sink.emit(&Event::ProgressLength {
            step: self.step.clone(),
            total,
        });
    }
    pub fn inc(&self, delta: u64) {
        self.sink.emit(&Event::ProgressInc {
            step: self.step.clone(),
            delta,
        });
    }
    pub fn message(&self, msg: impl Into<String>) {
        self.sink.emit(&Event::ProgressMessage {
            step: self.step.clone(),
            msg: msg.into(),
        });
    }
    pub fn metric(&self, name: &str, labels: BTreeMap<String, String>, value: i64) {
        self.sink.emit(&Event::Metric {
            step: self.step.clone(),
            name: name.to_string(),
            labels,
            value,
        });
    }
    pub fn log(&self, level: LogLevel, msg: impl Into<String>) {
        self.sink.emit(&Event::Log {
            step: self.step.clone(),
            level,
            msg: msg.into(),
            ts: None,
            stream: None,
            target: None,
            thread: None,
            fields: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Write` into a shared buffer so the test can read back what the
    /// sink wrote.
    #[derive(Clone, Default)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);
    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn ndjson_sink_writes_one_json_object_per_line() {
        let buf = SharedBuf::default();
        let sink = NdjsonSink::new(buf.clone());
        let p = StepProgress::new("slack.download".into(), Arc::new(sink));
        p.set_length(Some(42));
        p.inc(1);
        p.message("conversations.list page 1");

        let text = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        let events: Vec<Event> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(events.len(), 3);
        assert!(matches!(
            events[0],
            Event::ProgressLength {
                total: Some(42),
                ..
            }
        ));
    }

    /// The wire shape `step_protocol.md` documents, with the labels map
    /// dropped when empty so a step counting one thing writes the short
    /// form.
    #[test]
    fn metric_event_json_shape_matches_doc() {
        let e = Event::Metric {
            step: "slack/ingest".into(),
            name: "rows_upserted_total".into(),
            labels: BTreeMap::from([("table".to_string(), "slack_messages".to_string())]),
            value: 1234,
        };
        let j = serde_json::to_value(&e).unwrap();
        assert_eq!(j["event"], "metric");
        assert_eq!(j["labels"]["table"], "slack_messages");
        assert_eq!(j["value"], 1234);

        let bare: Event = serde_json::from_str(
            r#"{"event":"metric","step":"s","name":"api_requests_total","value":7}"#,
        )
        .unwrap();
        match bare {
            Event::Metric { labels, value, .. } => {
                assert!(labels.is_empty());
                assert_eq!(value, 7);
            }
            other => panic!("wrong variant: {other:?}"),
        }
    }

    #[test]
    fn event_json_shape_matches_doc() {
        let e = Event::ProgressInc {
            step: "slack.download".into(),
            delta: 1,
        };
        let j = serde_json::to_value(&e).unwrap();
        assert_eq!(j["event"], "progress_inc");
        assert_eq!(j["step"], "slack.download");
        assert_eq!(j["delta"], 1);

        let back: Event = serde_json::from_value(j).unwrap();
        match back {
            Event::ProgressInc { step, delta } => {
                assert_eq!(step, "slack.download");
                assert_eq!(delta, 1);
            }
            other => panic!("wrong variant: {other:?}"),
        }
    }
}
