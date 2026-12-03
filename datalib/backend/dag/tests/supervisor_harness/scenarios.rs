//! One small test per behaviour of the loop.

use std::time::Duration;

use datalib_dag::Event;
use datalib_supervisor_store::state::{StateKind, WaitKind};
use datalib_supervisor_store::store::RequestOutcome;

use crate::harness::{reads, source, Clocks, Harness, Seen, State, Step};

const SIGABRT: i32 = 6;
const SIGKILL: i32 = 9;

fn stops_soon() -> Clocks {
    Clocks {
        stop_grace: Duration::from_millis(50),
        ..Clocks::default()
    }
}

fn retries_at_once() -> Clocks {
    Clocks {
        backoff: Duration::ZERO,
        ..Clocks::default()
    }
}

/// A `queued` metric the loop keeps on `consumer` for what `producer` has
/// sealed and it has not read.
fn queued(e: &Seen, consumer: &str, producer: &str) -> Option<i64> {
    match e {
        Seen::Event(Event::Metric {
            step,
            name,
            labels,
            value,
        }) if step == consumer
            && name == "queued"
            && labels.get("from").map(String::as_str) == Some(producer) =>
        {
            Some(*value)
        }
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sync_runs_its_source_once_and_closes_done() {
    let mut h = Harness::new(&[source("a")]).await;
    let sync = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "ok v1").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);
    let end = h.ended("a", 1).await;
    assert_eq!(end.outcome, "succeeded");
    assert_eq!(end.exit_code, Some(0));
    h.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_mid_stall_ends_the_process_and_the_request() {
    let mut h = Harness::new(&[source("a")]).await;
    let sync = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "stall").await;
    h.stop(&sync).await;
    h.ack("a", "sigint").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Stopped);
    let end = h.ended("a", 1).await;
    assert_eq!(
        (end.outcome.as_str(), end.exit_code),
        ("stopped", Some(130))
    );
    h.finish().await;
}

/// Stopping, then Stopped: the row reads Running with a `stopping`
/// detail for as long as the process lives after its SIGINT.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_reads_stopping_until_the_process_ends() {
    let mut h = Harness::new(&[source("a")]).await;
    let sync = h.sync(&["a"]).await;
    h.started("a").await;
    // Deaf, but still reading instructions: it outlives its SIGINT until
    // told to end.
    h.run("a", "on_stop ignore").await;
    h.stop(&sync).await;
    h.ack("a", "sigint").await;
    h.until("a to read Stopping", |s| {
        let st = s.record.steps.get("a")?;
        let stopping = st.state_detail.as_deref()?.starts_with("stopping");
        (stopping && st.state.map(|k| k.as_str()) == Some("running")).then_some(())
    })
    .await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Stopped);
    h.run("a", "fail cancelled").await;
    let end = h.ended("a", 1).await;
    assert_eq!(end.outcome, "stopped", "{end:?}");
    h.until("a to stop reading Stopping", |s| {
        let st = s.record.steps.get("a")?;
        (st.state.map(|k| k.as_str()) != Some("running")).then_some(())
    })
    .await;
    h.finish().await;
}

/// A step deaf to its SIGINT is killed once the stop grace is up.
#[tokio::test(flavor = "multi_thread")]
async fn a_step_deaf_to_its_stop_is_killed_at_the_grace() {
    let mut h = Harness::with(&[source("a")], stops_soon()).await;
    let sync = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "on_stop ignore").await;
    h.run("a", "stall").await;
    h.stop(&sync).await;
    h.ack("a", "sigint").await;
    let end = h.ended("a", 1).await;
    assert_eq!(
        (end.outcome.as_str(), end.signal),
        ("stopped", Some(SIGKILL))
    );
    assert_eq!(h.closed(&sync).await, RequestOutcome::Stopped);
    h.finish().await;
}

/// Turning off stops a running step; turning on while its request is still
/// open runs it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_turned_off_step_stops_and_runs_again_on_turn_on() {
    let mut h = Harness::new(&[source("a"), source("b")]).await;
    let sync = h.sync(&["a", "b"]).await;
    h.started("a").await;
    h.started("b").await;
    h.run("a", "stall").await;
    h.turn_off("a").await;
    h.ack("a", "sigint").await;
    assert_eq!(h.ended("a", 1).await.outcome, "stopped");
    // b holds the request open.
    h.turn_on("a").await;
    h.started("a").await;
    h.run("a", "ok v1").await;
    h.run("b", "ok v1").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);
    assert_eq!(h.ended("a", 2).await.outcome, "succeeded");
    h.finish().await;
}

/// Whether `step`'s row says it waits out a backoff before attempt `next`.
fn backing_off(s: &State, step: &str, next: u32) -> Option<()> {
    let st = s.record.steps.get(step)?;
    let says =
        format!("waiting to retry after a transient failure: attempt {next} of 3 starts at ");
    (st.state == Some(StateKind::Waiting)
        && st.waiting_for == Some(WaitKind::Backoff)
        && st.state_detail.as_deref()?.starts_with(&says))
    .then_some(())
}

/// A transient failure ends its invocation: the step's row says it waits
/// to retry, and when. A stop during the backoff (an hour here) closes the
/// request at once, and nothing starts again. Before, the backoff was a
/// sleep inside the invocation, which a stop cut short.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_during_a_retry_backoff_ends_it_at_once() {
    let mut h = Harness::new(&[source("a")]).await;
    let sync = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "fail transient").await;
    let end = h.ended("a", 1).await;
    assert_eq!((end.outcome.as_str(), end.attempts), ("failed", 1));
    h.until("a to wait out its backoff", |s| backing_off(s, "a", 2))
        .await;
    h.stop(&sync).await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Stopped);
    assert_eq!(h.state().await.started("a"), 1);
    h.finish().await;
}

/// Turned off during its backoff, a step is off, and its request closes
/// without it.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_off_during_a_retry_backoff_ends_it_at_once() {
    let mut h = Harness::new(&[source("a")]).await;
    let sync = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "fail transient").await;
    h.until("a to wait out its backoff", |s| backing_off(s, "a", 2))
        .await;
    h.turn_off("a").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);
    assert_eq!(h.state().await.started("a"), 1);
    h.finish().await;
}

/// A transient failure is retried by a new invocation, which is handed
/// the next attempt's number in `DATALIB_DAG_ATTEMPT`.
#[tokio::test(flavor = "multi_thread")]
async fn a_transient_failure_is_retried_by_a_new_invocation() {
    let mut h = Harness::with(&[source("a")], retries_at_once()).await;
    let sync = h.sync(&["a"]).await;
    let first = h.started("a").await;
    h.run("a", "fail transient").await;
    let second = h.ack("a", "started 2").await;
    assert_ne!(first, second);
    h.run("a", "ok v1").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);
    let state = h.state().await;
    let ends: Vec<(&str, u32)> = state
        .ended("a")
        .into_iter()
        .map(|e| (e.outcome.as_str(), e.attempts))
        .collect();
    assert_eq!(ends, [("failed", 1), ("succeeded", 2)], "two invocations");
    h.finish().await;
}

/// Syncs made while a step runs cost exactly one more run between them.
#[tokio::test(flavor = "multi_thread")]
async fn rapid_syncs_while_running_cost_exactly_one_more_run() {
    let mut h = Harness::new(&[source("a")]).await;
    let first = h.sync(&["a"]).await;
    h.started("a").await;
    let more = [h.sync(&["a"]).await, h.sync(&["a"]).await];
    h.run("a", "ok v1").await;
    h.started("a").await;
    h.run("a", "ok v1").await;
    for id in [&first, &more[0], &more[1]] {
        assert_eq!(h.closed(id).await, RequestOutcome::Done);
    }
    assert_eq!(h.state().await.started("a"), 2);
    h.finish().await;
}

/// A burst of syncs on an idle loop runs the step one at a time — the
/// harness checks that on every start — and never more often than asked.
#[tokio::test(flavor = "multi_thread")]
async fn a_burst_of_syncs_while_idle_never_overlaps_or_runs_more_than_asked() {
    let mut h = Harness::new(&[source("a")]).await;
    for _ in 0..5 {
        h.tell("a", "ok v1");
    }
    let mut syncs = Vec::new();
    for _ in 0..5 {
        syncs.push(h.sync(&["a"]).await);
    }
    for id in &syncs {
        assert_eq!(h.closed(id).await, RequestOutcome::Done);
    }
    let runs = h.state().await.started("a");
    assert!((1..=5).contains(&runs), "{runs} runs for 5 syncs");
    h.finish().await;
}

/// A source added to the config mid-sync starts beside the one running.
#[tokio::test(flavor = "multi_thread")]
async fn a_source_added_mid_sync_starts_beside_the_running_one() {
    let mut h = Harness::new(&[source("a")]).await;
    let first = h.sync(&["a"]).await;
    h.started("a").await;
    h.edit_config(&[source("a"), source("b")]);
    let second = h.sync(&["b"]).await;
    h.started("b").await;
    assert_eq!(h.state().await.outcome(&first), None, "a still runs");
    h.run("b", "ok v1").await;
    h.run("a", "ok v1").await;
    assert_eq!(h.closed(&first).await, RequestOutcome::Done);
    assert_eq!(h.closed(&second).await, RequestOutcome::Done);
    h.finish().await;
}

/// A step that failed for a request still open is not run again for it
/// after a config edit: the swap carries what the loop knew of its last
/// attempt, not only what was in flight.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_step_is_not_retried_for_its_request_after_a_config_edit() {
    let mut h = Harness::new(&[source("a"), source("b")]).await;
    let sync = h.sync(&["a", "b"]).await;
    h.started("a").await;
    h.started("b").await;
    h.run("a", "fail data").await;
    h.ended("a", 1).await;

    h.edit_config(&[source("a"), source("b"), source("c")]);
    let other = h.sync(&["c"]).await;
    h.started("c").await;
    h.run("c", "ok v1").await;
    h.run("b", "ok v1").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Failed);
    assert_eq!(h.closed(&other).await, RequestOutcome::Done);
    assert_eq!(h.state().await.started("a"), 1);
    h.finish().await;
}

/// A step the config drops between two of its processes, while what it
/// reads is still being written, waits for nothing any more: its row
/// stops reading waiting, and the edit waits for nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_step_dropped_between_invocations_finishes_when_the_config_drops_it() {
    let mut h = Harness::new(&[source("a"), reads("c", &["a"])]).await;
    let sync = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "streams").await;
    h.run("a", "seal s1").await;
    h.started("c").await;
    h.run("c", "ok c1").await;
    h.ended("c", 1).await;

    h.edit_config(&[source("a"), source("b")]);
    let other = h.sync(&["b"]).await;
    h.started("b").await;
    h.until("c to wait for nothing", |s| {
        let c = s.record.steps.get("c")?;
        (c.state.is_none() && c.last_invocation.as_ref()?.status == "succeeded").then_some(())
    })
    .await;
    h.run("b", "ok v1").await;
    h.run("a", "ok s2").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);
    assert_eq!(h.closed(&other).await, RequestOutcome::Done);
    h.finish().await;
}

/// A consumer that has read every seal so far, with its producer still
/// writing, has no process working: its `steps` row says it waits for that
/// producer, not that it runs, until the next seal starts it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_step_between_invocations_is_recorded_waiting_for_its_producer() {
    let mut h = Harness::new(&chain()).await;
    let sync = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "streams").await;
    h.run("a", "seal s1").await;
    h.started("c").await;
    h.run("c", "ok c1").await;
    h.ended("c", 1).await;
    h.until("c to wait for a's next seal", |s| {
        let c = s.record.steps.get("c")?;
        (c.state == Some(StateKind::Waiting)
            && c.waiting_for == Some(WaitKind::Upstream)
            && c.state_detail.as_deref() == Some("waiting for a"))
        .then_some(())
    })
    .await;
    h.run("a", "ok s2").await;
    h.started("c").await;
    h.run("c", "ok c2").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);
    h.finish().await;
}

/// How each process ended is what its `invocations` row says: an exit
/// code, an abort, a SIGKILL. None of them wrote an outcome, so none is
/// retried.
#[tokio::test(flavor = "multi_thread")]
async fn each_way_a_process_ends_is_recorded() {
    let mut h = Harness::new(&[source("a"), source("b"), source("c")]).await;
    let sync = h.sync(&["a", "b", "c"]).await;
    for step in ["a", "b", "c"] {
        h.started(step).await;
    }
    h.run("a", "exit 3").await;
    h.run("b", "crash").await;
    h.run("c", "kill").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Failed);
    let a = h.ended("a", 1).await;
    let b = h.ended("b", 1).await;
    let c = h.ended("c", 1).await;
    assert_eq!((a.outcome.as_str(), a.exit_code), ("failed", Some(3)));
    assert_eq!((b.outcome.as_str(), b.signal), ("failed", Some(SIGABRT)));
    assert_eq!((c.outcome.as_str(), c.signal), ("failed", Some(SIGKILL)));
    for end in [&a, &b, &c] {
        assert_eq!(end.attempts, 1, "{end:?}");
    }
    h.finish().await;
}

fn chain() -> Vec<Step> {
    vec![source("a"), reads("c", &["a"])]
}

/// A consumer runs when what it reads moves, and not when it does not;
/// it is handed the version the loop recorded.
#[tokio::test(flavor = "multi_thread")]
async fn a_consumer_runs_only_when_its_producers_version_moves() {
    let mut h = Harness::new(&chain()).await;
    let sync = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "ok v1").await;
    h.started("c").await;
    h.run("c", "ok c1").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);

    let again = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "ok v1").await;
    assert_eq!(h.closed(&again).await, RequestOutcome::Done);
    assert_eq!(h.state().await.started("c"), 1, "nothing moved for c");

    let moved = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "ok v2").await;
    h.started("c").await;
    h.run("c", "ok c2").await;
    assert_eq!(h.closed(&moved).await, RequestOutcome::Done);
    h.finish().await;
}

/// The consumer is handed exactly what the loop recorded for its producer.
#[tokio::test(flavor = "multi_thread")]
async fn a_consumer_is_handed_the_version_the_loop_recorded() {
    let mut h = Harness::new(&chain()).await;
    let sync = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "ok v1").await;
    h.started("c").await;
    h.tell("c", "reads");
    let reads = h
        .wait("c's reads", |s| match s {
            Seen::Ack { step, what, .. } if step == "c" && what.starts_with("reads ") => {
                Some(what["reads ".len()..].to_string())
            }
            _ => None,
        })
        .await;
    let recorded = h
        .until("a's version in the record", |s| {
            s.version("a").map(str::to_string)
        })
        .await;
    let handed: std::collections::BTreeMap<String, String> = serde_json::from_str(&reads).unwrap();
    assert_eq!(handed.get("a"), Some(&recorded));
    assert!(recorded.ends_with(":v1"), "{recorded}");
    h.run("c", "ok c1").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);
    h.finish().await;
}

/// `start = "after_inputs_settle"`: the consumer of a streaming producer
/// is not started on its seals, and runs once, on what it ended with.
#[tokio::test(flavor = "multi_thread")]
async fn a_step_that_waits_for_settled_inputs_runs_once_after_its_producer_ends() {
    let mut h = Harness::new(&[source("a"), reads("c", &["a"]).after_inputs_settle()]).await;
    let sync = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "streams").await;
    h.run("a", "seal s1").await;
    h.run("a", "seal s2").await;
    h.until("c to wait for a after its seals", |s| {
        let sealed = s.version("a").is_some_and(|v| v.ends_with(":s2"));
        (sealed && s.detail("c") == Some("waiting for a")).then_some(())
    })
    .await;
    assert_eq!(h.state().await.started("c"), 0);
    h.run("a", "ok s3").await;
    h.started("c").await;
    let reads = h.env("c", "DATALIB_READS").await;
    assert!(reads.contains(":s3\""), "{reads}");
    h.run("c", "ok c1").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);
    assert_eq!(h.state().await.started("c"), 1);
    h.finish().await;
}

/// A first run is told every input changed; a later one only what moved.
/// Guards against a first run being told nothing: a step that took the
/// empty list for "nothing to do" did nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_run_is_told_every_input_changed() {
    let steps = [source("a"), source("b"), reads("c", &["a", "b"])];
    let mut h = Harness::new(&steps).await;
    let first = h.sync(&["a", "b"]).await;
    h.started("a").await;
    h.started("b").await;
    h.run("a", "ok a1").await;
    h.run("b", "ok b1").await;
    h.started("c").await;
    assert_eq!(h.env("c", "DATALIB_DAG_CHANGED_INPUTS").await, "a,b");
    h.run("c", "ok c1").await;
    assert_eq!(h.closed(&first).await, RequestOutcome::Done);

    let again = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "ok a2").await;
    h.started("c").await;
    assert_eq!(h.env("c", "DATALIB_DAG_CHANGED_INPUTS").await, "a");
    h.run("c", "ok c2").await;
    assert_eq!(h.closed(&again).await, RequestOutcome::Done);
    h.finish().await;
}

/// A consumer still runs on what a failed input committed, and is told
/// which input that is: in the run the input failed in, and in a later
/// run, from the loop's store.
#[tokio::test(flavor = "multi_thread")]
async fn a_consumer_is_told_which_inputs_failed() {
    let steps = [source("a"), source("b"), reads("c", &["a", "b"])];
    let mut h = Harness::new(&steps).await;
    let first = h.sync(&["a", "b"]).await;
    h.started("a").await;
    h.started("b").await;
    h.run("a", "ok a1").await;
    h.run("b", "ok b1").await;
    h.started("c").await;
    assert_eq!(h.env("c", "DATALIB_DAG_FAILED_INPUTS").await, "");
    h.run("c", "ok c1").await;
    assert_eq!(h.closed(&first).await, RequestOutcome::Done);
    h.run_over().await;

    let failing = h.sync(&["b"]).await;
    h.started("b").await;
    h.run("b", "seal b2").await;
    h.run("b", "fail data").await;
    h.started("c").await;
    assert_eq!(h.env("c", "DATALIB_DAG_FAILED_INPUTS").await, "b");
    assert_eq!(h.env("c", "DATALIB_DAG_CHANGED_INPUTS").await, "b");
    h.run("c", "ok c2").await;
    assert_eq!(h.closed(&failing).await, RequestOutcome::Failed);
    h.run_over().await;

    let other = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "ok a2").await;
    h.started("c").await;
    assert_eq!(h.env("c", "DATALIB_DAG_FAILED_INPUTS").await, "b");
    assert_eq!(h.env("c", "DATALIB_DAG_CHANGED_INPUTS").await, "a");
    h.run("c", "ok c3").await;
    assert_eq!(h.closed(&other).await, RequestOutcome::Done);
    h.finish().await;
}

/// A consumer runs on each seal of a streaming producer, one process at a
/// time, and its queue rises on seals and drains on reads.
#[tokio::test(flavor = "multi_thread")]
async fn a_consumer_runs_on_each_seal_of_a_streaming_producer() {
    let mut h = Harness::new(&chain()).await;
    let sync = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "streams").await;
    h.run("a", "seal s1 5").await;
    h.wait("c's queue to rise to 5", |s| {
        queued(s, "c", "a").filter(|v| *v == 5)
    })
    .await;
    h.started("c").await;
    h.run("c", "ok c1").await;
    h.wait("c's queue to drain", |s| {
        queued(s, "c", "a").filter(|v| *v == 0)
    })
    .await;
    h.run("a", "seal s2 3").await;
    h.started("c").await;
    h.run("c", "ok c2").await;
    h.run("a", "ok s3").await;
    h.started("c").await;
    h.run("c", "ok c3").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);
    assert_eq!(h.state().await.started("c"), 3);
    h.finish().await;
}

/// A consumer whose first pass crashed and whose next, on the producer's
/// next seal, succeeded was recorded as succeeded with no error: the crash
/// was only its own stderr, at info. The failed invocation is an error
/// line in the run store, filed under the request it served, and a count
/// of failed passes the Manage row reads.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_invocation_that_runs_again_is_an_error_and_a_count() {
    let mut h = Harness::recording(&chain()).await;
    let sync = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "streams").await;
    h.run("a", "seal s1").await;
    h.started("c").await;
    h.run("c", "stderr Traceback: boom").await;
    h.run("c", "exit 1").await;
    assert_eq!(h.ended("c", 1).await.outcome, "failed");
    h.run("a", "ok s2").await;
    h.started("c").await;
    h.run("c", "ok c1").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);
    assert_eq!(
        h.state().await.record.steps["c"]
            .last_invocation
            .as_ref()
            .map(|r| r.status.as_str()),
        Some("succeeded"),
        "the run reports the last pass"
    );
    h.wait("the busy period to end", |s| {
        matches!(s, Seen::Host(l) if l == "busy period over").then_some(())
    })
    .await;

    let root = h.root.path().to_path_buf();
    let errors: Vec<String> = datalib_runs::log_after(&root, &sync, Some("c"), 0, 100)
        .await
        .unwrap()
        .into_iter()
        .filter(|l| l.level == "error")
        .map(|l| l.msg.clone())
        .collect();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].starts_with("step c exited with exit status: 1")
            && errors[0].contains("Traceback: boom"),
        "{errors:?}"
    );
    let failed: Vec<(String, i64)> =
        datalib_runs::latest_metric(&root, datalib_metrics::FAILED_PROCESSES)
            .await
            .unwrap()
            .into_iter()
            .map(|m| (m.step, m.value))
            .collect();
    assert_eq!(failed, [("a".to_string(), 0), ("c".to_string(), 1)]);
    h.finish().await;
}

/// A producer that does not stream holds its consumer back even when it
/// seals: what it wrote may be half-done.
#[tokio::test(flavor = "multi_thread")]
async fn a_producer_that_does_not_stream_keeps_its_consumer_waiting_until_it_ends() {
    let mut h = Harness::new(&chain()).await;
    let sync = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "seal s1").await;
    h.until("c to wait for a after the seal", |s| {
        let moved = s.version("a").is_some_and(|v| v.contains("s1"));
        (moved && s.detail("c") == Some("waiting for a")).then_some(())
    })
    .await;
    assert_eq!(h.state().await.started("c"), 0);
    h.run("a", "ok v1").await;
    h.started("c").await;
    h.run("c", "ok c1").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);
    h.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_a_streaming_producers_request_stops_its_consumer() {
    let mut h = Harness::new(&chain()).await;
    let sync = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "streams").await;
    h.run("a", "seal s1").await;
    h.started("c").await;
    h.run("c", "stall").await;
    h.stop(&sync).await;
    h.ack("a", "sigint").await;
    h.ack("c", "sigint").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Stopped);
    assert_eq!(h.ended("a", 1).await.outcome, "stopped");
    assert_eq!(h.ended("c", 1).await.outcome, "stopped");
    h.finish().await;
}

/// Turning off the producer stops it; the consumer's running process
/// finishes.
#[tokio::test(flavor = "multi_thread")]
async fn turning_off_a_streaming_producer_lets_its_consumer_finish() {
    let mut h = Harness::new(&chain()).await;
    let sync = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "streams").await;
    h.run("a", "seal s1").await;
    h.started("c").await;
    h.turn_off("a").await;
    h.ack("a", "sigint").await;
    h.run("c", "ok c1").await;
    assert_eq!(h.ended("c", 1).await.outcome, "succeeded");
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);
    h.finish().await;
}

/// A consumer turned off waits out its producer's seals and runs once,
/// on the newest, when turned on.
#[tokio::test(flavor = "multi_thread")]
async fn a_turned_off_consumer_waits_out_seals_and_runs_on_turn_on() {
    let mut h = Harness::new(&chain()).await;
    h.turn_off("c").await;
    let sync = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "streams").await;
    h.run("a", "seal s1").await;
    h.run("a", "seal s2").await;
    h.until("c to read off after the seals", |s| {
        let sealed = s.version("a").is_some_and(|v| v.contains("s2"));
        (sealed && s.detail("c") == Some("turned off by person")).then_some(())
    })
    .await;
    assert_eq!(h.state().await.started("c"), 0);
    h.turn_on("c").await;
    h.started("c").await;
    h.tell("c", "reads");
    let reads = h
        .wait("c's reads", |s| match s {
            Seen::Ack { step, what, .. } if step == "c" && what.starts_with("reads ") => {
                Some(what.clone())
            }
            _ => None,
        })
        .await;
    assert!(reads.contains("s2"), "{reads}");
    h.run("c", "ok c1").await;
    h.run("a", "ok s3").await;
    h.started("c").await;
    h.run("c", "ok c2").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);
    h.finish().await;
}

/// Ctrl-C: the host going stops every step it started, and leaves the
/// requests open for the next loop.
#[tokio::test(flavor = "multi_thread")]
async fn stopping_the_host_stops_every_step_and_leaves_requests_open() {
    let mut h = Harness::new(&[source("a"), source("b")]).await;
    let sync = h.sync(&["a", "b"]).await;
    h.started("a").await;
    h.started("b").await;
    h.run("a", "stall").await;
    h.stop_host().await;
    h.ack("a", "sigint").await;
    h.ack("b", "sigint").await;
    assert_eq!(
        h.state().await.outcome(&sync),
        None,
        "left for the next loop"
    );
    h.finish().await;
}

// Graphs: all the parallelism the rules allow, and no more.

/// Fan-out: every consumer of a streaming producer starts on its seal,
/// all at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_fan_out_starts_every_consumer_on_one_seal() {
    let steps = [
        source("a"),
        reads("c1", &["a"]),
        reads("c2", &["a"]),
        reads("c3", &["a"]),
    ];
    let mut h = Harness::new(&steps).await;
    let sync = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "streams").await;
    h.run("a", "seal s1").await;
    // All three are started before any is told to end.
    for c in ["c1", "c2", "c3"] {
        h.started(c).await;
    }
    for c in ["c1", "c2", "c3"] {
        h.run(c, "ok v1").await;
    }
    h.run("a", "ok s1").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);
    h.finish().await;
}

/// Fan-in: a consumer of two streaming sources starts on the first one's
/// seal without waiting for the other, and runs again for the second.
#[tokio::test(flavor = "multi_thread")]
async fn a_fan_in_does_not_wait_for_its_slowest_source() {
    let steps = [source("a"), source("b"), reads("d", &["a", "b"])];
    let mut h = Harness::new(&steps).await;
    let sync = h.sync(&["a", "b"]).await;
    h.started("a").await;
    h.started("b").await;
    h.run("a", "streams").await;
    h.run("b", "streams").await;
    h.run("a", "seal a1").await;
    h.started("d").await;
    h.run("b", "seal b1").await;
    h.run("d", "ok d1").await;
    h.started("d").await;
    h.run("d", "ok d2").await;
    h.run("a", "ok a1").await;
    h.run("b", "ok b1").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);
    assert_eq!(h.state().await.started("d"), 2);
    h.finish().await;
}

/// A streaming chain: each hop starts on the seal of the one before, so
/// all three run at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_streaming_chain_runs_every_hop_at_once() {
    let steps = [source("a"), reads("c", &["a"]), reads("e", &["c"])];
    let mut h = Harness::new(&steps).await;
    let sync = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "streams").await;
    h.run("a", "seal a1").await;
    h.started("c").await;
    h.run("c", "streams").await;
    h.run("c", "seal c1").await;
    h.started("e").await;
    // a, c and e are all running now.
    h.run("e", "ok e1").await;
    h.run("c", "ok c1").await;
    h.run("a", "ok a1").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);
    h.finish().await;
}

// A fan-in under pressure: wake-ups in bursts, mixed with stops and switches.

/// The versions `step` was handed, input → version, from its `reads` ack.
async fn handed(h: &mut Harness, step: &str) -> std::collections::BTreeMap<String, String> {
    h.tell(step, "reads");
    let json = h
        .wait("the versions it was handed", |s| match s {
            Seen::Ack { step: st, what, .. } if st == step && what.starts_with("reads ") => {
                Some(what["reads ".len()..].to_string())
            }
            _ => None,
        })
        .await;
    serde_json::from_str(&json).unwrap()
}

fn fan_in(sources: &[&str]) -> Vec<Step> {
    let mut steps: Vec<Step> = sources.iter().map(|s| source(s)).collect();
    steps.push(reads("d", sources));
    steps
}

/// Seals from three sources arriving while the fan-in runs, in a burst,
/// cost it exactly one more process, which reads the newest of each.
#[tokio::test(flavor = "multi_thread")]
async fn a_burst_of_seals_costs_a_running_fan_in_exactly_one_more_invocation_on_the_newest() {
    let mut h = Harness::new(&fan_in(&["a", "b", "c"])).await;
    let sync = h.sync(&["a", "b", "c"]).await;
    for s in ["a", "b", "c"] {
        h.started(s).await;
        h.run(s, "streams").await;
    }
    h.run("a", "seal a1").await;
    h.started("d").await;
    for (s, v) in [("b", "b1"), ("c", "c1"), ("a", "a2"), ("b", "b2")] {
        h.run(s, &format!("seal {v}")).await;
    }
    h.run("d", "ok d1").await;
    h.started("d").await;
    let read = handed(&mut h, "d").await;
    for (input, v) in [("a", ":a2"), ("b", ":b2"), ("c", ":c1")] {
        assert!(read[input].ends_with(v), "{input}: {read:?}");
    }
    h.run("d", "ok d2").await;
    // Each source ends on the version it last sealed: nothing moves.
    for (s, v) in [("a", "a2"), ("b", "b2"), ("c", "c1")] {
        h.run(s, &format!("ok {v}")).await;
    }
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);
    assert_eq!(h.state().await.started("d"), 2);
    h.finish().await;
}

/// The requests a step's `LoopState` entry says it still has work in.
fn served(s: &State, step: &str) -> Vec<String> {
    s.record
        .steps
        .get(step)
        .map(|r| r.requests.clone())
        .unwrap_or_default()
}

/// Sync everything: one sync per source, opened at once, all feeding one
/// fan-in. A source done with its download serves none of them — its row
/// offers Sync — while the fan-in, waiting on the sources still running,
/// serves every sync. It runs once, after the last, and every sync stays
/// open until that process has ended.
#[tokio::test(flavor = "multi_thread")]
async fn syncs_of_every_source_share_the_fan_in_and_close_with_its_last_invocation() {
    let mut h = Harness::new(&fan_in(&["a", "b", "c"])).await;
    let syncs = [
        h.sync(&["a"]).await,
        h.sync(&["b"]).await,
        h.sync(&["c"]).await,
    ];
    for s in ["a", "b", "c"] {
        h.started(s).await;
    }
    h.run("a", "ok a1").await;
    h.until("a to serve nothing, and d every sync", |s| {
        (served(s, "a").is_empty() && served(s, "d") == syncs).then_some(())
    })
    .await;
    let state = h.state().await;
    assert_eq!(served(&state, "b"), [syncs[1].as_str()]);
    assert_eq!(served(&state, "c"), [syncs[2].as_str()]);
    assert_eq!(state.started("d"), 0, "d waits for b and c to finish");

    h.run("b", "ok b1").await;
    h.run("c", "ok c1").await;
    h.started("d").await;
    let state = h.state().await;
    assert_eq!(
        state.outcome(&syncs[0]),
        None,
        "a's sync is open until d has read it"
    );
    h.run("d", "ok d1").await;
    for id in &syncs {
        assert_eq!(h.closed(id).await, RequestOutcome::Done);
    }
    let state = h.state().await;
    assert_eq!(state.started("d"), 1);
    for step in ["a", "b", "c", "d"] {
        assert!(
            served(&state, step).is_empty(),
            "{step}: {:?}",
            served(&state, step)
        );
    }
    h.finish().await;
}

/// A fan-in serving two syncs outlives the stop of one: the other still
/// wants it, and it runs again when that one's source seals.
#[tokio::test(flavor = "multi_thread")]
async fn stopping_one_of_two_syncs_a_fan_in_serves_leaves_it_to_the_other() {
    let mut h = Harness::new(&fan_in(&["a", "b"])).await;
    let sync_a = h.sync(&["a"]).await;
    let sync_b = h.sync(&["b"]).await;
    for s in ["a", "b"] {
        h.started(s).await;
        h.run(s, "streams").await;
    }
    h.run("a", "seal a1").await;
    h.started("d").await;
    h.stop(&sync_a).await;
    h.ack("a", "sigint").await;
    assert_eq!(h.closed(&sync_a).await, RequestOutcome::Stopped);
    // Not stopped: it takes an instruction and ends on its own.
    h.run("d", "ok d1").await;
    assert_eq!(h.ended("d", 1).await.outcome, "succeeded");
    h.run("b", "seal b1").await;
    h.started("d").await;
    h.run("d", "ok d2").await;
    h.run("b", "ok b1").await;
    assert_eq!(h.closed(&sync_b).await, RequestOutcome::Done);
    h.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_every_sync_a_fan_in_serves_stops_it() {
    let mut h = Harness::new(&fan_in(&["a", "b"])).await;
    let syncs = [h.sync(&["a"]).await, h.sync(&["b"]).await];
    for s in ["a", "b"] {
        h.started(s).await;
        h.run(s, "streams").await;
    }
    h.run("a", "seal a1").await;
    h.started("d").await;
    h.run("d", "stall").await;
    for id in &syncs {
        h.stop(id).await;
    }
    h.ack("d", "sigint").await;
    assert_eq!(h.ended("d", 1).await.outcome, "stopped");
    for id in &syncs {
        assert_eq!(h.closed(id).await, RequestOutcome::Stopped);
    }
    h.finish().await;
}

/// What the loop committed, as heard, from `id`'s stop to its close.
async fn stop_to_close(h: &mut Harness, id: &str) -> Vec<String> {
    let closed = format!("request closed {id}");
    h.wait(&format!("{closed:?} to be heard"), |s| {
        matches!(s, Seen::Heard(l) if *l == closed).then_some(())
    })
    .await;
    let heard = h.heard();
    let asked = format!("stop asked {id}");
    let from = heard
        .iter()
        .position(|l| *l == asked)
        .expect("the stop was heard");
    let to = heard.iter().position(|l| *l == closed).expect("just heard");
    heard[from..=to].to_vec()
}

/// A stopped sync closes only after the loop has saved `steps` rows in
/// which no step names it, so a reader that sees it closed never finds a
/// step still serving it. Guards against the loop closing it the moment it
/// read the stop and removing it from the steps' `requests` on the save
/// after.
#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_sync_is_let_go_of_before_it_closes() {
    let mut h = Harness::new(&[source("a")]).await;
    let sync = h.sync(&["a"]).await;
    h.started("a").await;
    // Deaf, so it is still running, and could still name the sync, after.
    h.run("a", "on_stop ignore").await;
    h.until("a to serve the sync", |s| {
        (served(s, "a") == [sync.as_str()]).then_some(())
    })
    .await;
    h.stop(&sync).await;
    let committed = stop_to_close(&mut h, &sync).await;
    assert!(
        committed.iter().any(|l| l == "record saved"),
        "closed before any save let go of it: {committed:?}"
    );
    let state = h.state().await;
    assert!(served(&state, "a").is_empty(), "{:?}", served(&state, "a"));
    h.run("a", "fail cancelled").await;
    assert_eq!(h.ended("a", 1).await.outcome, "stopped");
    h.finish().await;
}

/// The same for a sync the loop set aside, whose step its config lacks:
/// that step's `requests` names it until a save removes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_sync_set_aside_is_let_go_of_before_it_closes() {
    let mut h = Harness::new(&[source("a")]).await;
    let sync = h.sync(&["a"]).await;
    h.started("a").await;
    let aside = h.sync(&["x"]).await;
    h.until("x to wait on the sync set aside", |s| {
        (served(s, "x") == [aside.as_str()]).then_some(())
    })
    .await;
    h.stop(&aside).await;
    let committed = stop_to_close(&mut h, &aside).await;
    assert!(
        committed.iter().any(|l| l == "record saved"),
        "closed before any save let go of it: {committed:?}"
    );
    assert!(served(&h.state().await, "x").is_empty());
    h.run("a", "ok v1").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);
    h.finish().await;
}

/// A fan-in turned off waits out a burst of seals and runs once turned on,
/// on the newest of each input.
#[tokio::test(flavor = "multi_thread")]
async fn a_turned_off_fan_in_waits_out_a_burst_and_runs_once_on_turn_on() {
    let mut h = Harness::new(&fan_in(&["a", "b"])).await;
    h.turn_off("d").await;
    let sync = h.sync(&["a", "b"]).await;
    for s in ["a", "b"] {
        h.started(s).await;
        h.run(s, "streams").await;
    }
    for (s, v) in [("a", "a1"), ("b", "b1"), ("a", "a2"), ("b", "b2")] {
        h.run(s, &format!("seal {v}")).await;
    }
    h.until("d to read off after the burst", |s| {
        let sealed = s.version("a").is_some_and(|v| v.ends_with(":a2"))
            && s.version("b").is_some_and(|v| v.ends_with(":b2"));
        (sealed && s.detail("d") == Some("turned off by person")).then_some(())
    })
    .await;
    assert_eq!(h.state().await.started("d"), 0);
    h.turn_on("d").await;
    h.started("d").await;
    let read = handed(&mut h, "d").await;
    assert!(
        read["a"].ends_with(":a2") && read["b"].ends_with(":b2"),
        "{read:?}"
    );
    h.run("d", "ok d1").await;
    h.run("a", "ok a2").await;
    h.run("b", "ok b2").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);
    assert_eq!(h.state().await.started("d"), 1);
    h.finish().await;
}

/// A step that says it failed is not a stopped run, though the loop had
/// just asked it to stop: its failure stands, and turning it on does not run it
/// again for the request it failed. (One that exits with no word after a
/// stop was asked is taken to have stopped: that is all a plain command
/// can tell us.)
#[tokio::test(flavor = "multi_thread")]
async fn a_step_that_fails_after_being_asked_to_stop_is_a_failure_not_a_stop() {
    // `b` holds the request open across turning it off and on.
    let mut h = Harness::new(&[source("a"), source("b")]).await;
    let sync = h.sync(&["a", "b"]).await;
    h.started("a").await;
    h.started("b").await;
    h.run("a", "on_stop ignore").await;
    h.turn_off("a").await;
    h.ack("a", "sigint").await;
    h.run("a", "fail data").await;
    assert_eq!(h.ended("a", 1).await.outcome, "failed");
    h.turn_on("a").await;
    h.run("b", "ok v1").await;
    h.until("the request to close, or a to run again", |s| {
        (s.outcome(&sync).is_some() || s.started("a") > 1).then_some(())
    })
    .await;
    assert_eq!(
        h.state().await.started("a"),
        1,
        "a failure is not run again"
    );
    assert_eq!(h.closed(&sync).await, RequestOutcome::Failed);
    h.finish().await;
}

/// A reset asked for mid-sync stops only its own step, empties it at
/// once rather than when the sync ends, and runs what reads it; the rest
/// of the sync goes on, and the reset step is not downloaded again.
#[tokio::test(flavor = "multi_thread")]
async fn a_reset_mid_sync_stops_only_its_step_and_is_done_at_once() {
    let mut h = Harness::new(&[source("a"), source("b"), reads("c", &["a"])]).await;
    let sync = h.sync(&["a", "b"]).await;
    h.started("a").await;
    h.started("b").await;
    h.run("a", "stall").await;
    let reset = h.reset(&["a"]).await;
    h.ack("a", "sigint").await;
    h.ack("a", "reset").await;
    h.run("a", "ok r1").await;
    assert_eq!(h.wiped(&reset).await, None);
    let version = h.state().await.version("a").map(str::to_string);
    assert!(
        version.as_deref().is_some_and(|v| v.ends_with(":r1")),
        "{version:?}"
    );
    // What reads the emptied step runs while b is still downloading.
    h.started("c").await;
    h.run("c", "ok c1").await;
    assert_eq!(h.state().await.outcome(&sync), None, "b still runs");
    h.run("b", "ok v1").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);
    assert_eq!(h.state().await.started("a"), 1, "a is not downloaded again");
    h.finish().await;
}

/// A reset with nothing running starts a run of its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_reset_while_idle_empties_the_step_and_runs_what_reads_it() {
    let mut h = Harness::new(&[source("a"), reads("c", &["a"])]).await;
    let sync = h.sync(&["a"]).await;
    h.started("a").await;
    h.run("a", "ok v1").await;
    h.started("c").await;
    h.run("c", "ok c1").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);

    let reset = h.reset(&["a"]).await;
    h.ack("a", "reset").await;
    h.run("a", "ok r1").await;
    assert_eq!(h.wiped(&reset).await, None);
    h.started("c").await;
    h.run("c", "ok c2").await;
    h.ended("c", 2).await;
    let version = h.state().await.version("a").map(str::to_string);
    assert!(
        version.as_deref().is_some_and(|v| v.ends_with(":r1")),
        "{version:?}"
    );
    h.finish().await;
}

/// A purge of a group the config dropped while its step was running
/// stops that step and deletes its tree at once, rather than waiting for
/// the step or the sync; the other source's sync goes on.
#[tokio::test(flavor = "multi_thread")]
async fn a_purge_mid_sync_stops_the_groups_step_and_deletes_its_tree_at_once() {
    let mut h = Harness::new(&[source("a"), source("b")]).await;
    let sync = h.sync(&["a", "b"]).await;
    h.started("a").await;
    h.started("b").await;
    h.run("a", "write x").await;
    h.run("a", "stall").await;
    let tree = h.root.path().join("a");
    assert!(tree.exists());

    h.edit_config(&[source("b")]);
    let purge = h.purge(&["a"]).await;
    h.ack("a", "sigint").await;
    assert_eq!(h.wiped(&purge).await, None);
    assert!(!tree.exists(), "a's tree is deleted");
    assert!(!h.state().await.record.steps.contains_key("a"));
    assert_eq!(h.state().await.outcome(&sync), None, "b still runs");
    h.run("b", "ok v1").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);
    h.finish().await;
}

/// What a wipe may not touch it is refused, and says why.
#[tokio::test(flavor = "multi_thread")]
async fn a_wipe_of_what_the_config_still_runs_or_lacks_is_refused() {
    let mut h = Harness::new(&[source("a")]).await;
    let purge = h.purge(&["a"]).await;
    let why = h.wiped(&purge).await.expect("refused");
    assert!(why.contains("still has \"a\""), "{why}");
    let reset = h.reset(&["nope"]).await;
    let why = h.wiped(&reset).await.expect("refused");
    assert!(why.contains("no step \"nope\""), "{why}");
    h.finish().await;
}

/// A step a sync reaches through what it reads, not as a root, is still
/// stopped for a reset, and rebuilt once it is empty.
#[tokio::test(flavor = "multi_thread")]
async fn a_reset_stops_a_step_a_sync_reaches_downstream() {
    let mut h = Harness::new(&[source("a"), source("b"), reads("c", &["a"])]).await;
    let sync = h.sync(&["a", "b"]).await;
    h.started("a").await;
    h.started("b").await;
    h.run("a", "ok v1").await;
    h.started("c").await;
    h.run("c", "stall").await;
    let reset = h.reset(&["c"]).await;
    h.ack("c", "sigint").await;
    h.ack("c", "reset").await;
    h.run("c", "ok r1").await;
    assert_eq!(h.wiped(&reset).await, None);
    h.started("c").await;
    h.run("c", "ok c2").await;
    h.run("b", "ok v1").await;
    assert_eq!(h.closed(&sync).await, RequestOutcome::Done);
    h.finish().await;
}

/// A fan-in whose pattern matches nothing, as `*/embed` does where no
/// source is searched by meaning, is not a source: Sync all builds it
/// once and then leaves it alone, rather than running it on every sync.
#[tokio::test(flavor = "multi_thread")]
async fn a_fan_in_whose_pattern_matches_nothing_runs_only_when_stale() {
    let mut h = Harness::new(&[source("a/ingest"), reads("index/map", &["*/embed"])]).await;
    let first = h.sync_all().await;
    h.started("a/ingest").await;
    h.run("a/ingest", "ok v1").await;
    h.started("index/map").await;
    h.run("index/map", "ok m1").await;
    assert_eq!(h.closed(&first).await, RequestOutcome::Done);

    h.tell("index/map", "ok m2");
    let again = h.sync_all().await;
    h.started("a/ingest").await;
    h.run("a/ingest", "ok v2").await;
    assert_eq!(h.closed(&again).await, RequestOutcome::Done);
    assert_eq!(h.state().await.started("index/map"), 1);
    h.finish().await;
}
