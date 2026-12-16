//! SIGINT or SIGTERM to a running `datalib-step` ingest ends it at the
//! next unit boundary with a final commit — the last seal — and a
//! `cancelled` outcome. The real binary runs a slack playback slowed by
//! `DATALIB_HTTP_PLAYBACK_DELAY_MS`; the signal is sent when its stdout
//! reports the first channel done, so nothing here waits on the clock.
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use datalib_etl_slack::recorded::record_workspace;
use datalib_etl_slack::synthesize::SlackSynth;
use datalib_etl_web::synthesize::Synthesizer;
use serde_json::{json, Value};

const STEP: &str = "work-slack/ingest";

pub(crate) fn doltlite(db: &Path, sql: &str) -> Vec<String> {
    let bin = std::env::var_os("DOLTLITE_BIN").expect("DOLTLITE_BIN");
    let out = Command::new(bin)
        .arg("-readonly")
        .arg(db)
        .arg(sql)
        .output()
        .expect("run doltlite");
    assert!(
        out.status.success(),
        "doltlite failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn sigint_ends_the_ingest_at_a_channel_boundary_with_a_final_commit() {
    stops_at_a_channel_boundary_with_a_final_commit(rustix::process::Signal::INT);
}

/// SIGTERM is what a process manager (supervisord, Docker) sends to stop
/// a program, giving it a while before SIGKILL. It ended a step at once,
/// discarding what it had fetched since its last seal.
#[test]
fn sigterm_ends_the_ingest_at_a_channel_boundary_with_a_final_commit() {
    stops_at_a_channel_boundary_with_a_final_commit(rustix::process::Signal::TERM);
}

fn stops_at_a_channel_boundary_with_a_final_commit(signal: rustix::process::Signal) {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("root");
    let api = d.path().join("input_raw");
    let playback = d.path().join("playback");
    fs::create_dir_all(&root).unwrap();
    record_workspace(&api, &["C1", "C2", "C3", "C4", "C5"], |i, c| {
        json!([{"ts": format!("1735689600.0001{i:02}"), "user": "U1", "text": format!("in {c}")}])
    })
    .unwrap();
    SlackSynth::new(&api).synthesize(&playback).unwrap();
    let params = d.path().join("params.json");
    fs::write(
        &params,
        json!({"api": {"media": false, "dms": false}}).to_string(),
    )
    .unwrap();

    let bin = std::env::var_os("DATALIB_STEP_BIN").expect("DATALIB_STEP_BIN");
    let mut child = Command::new(bin)
        .env(
            "DATALIB_DAG_PARAMS",
            std::fs::read_to_string(&params).unwrap(),
        )
        .env("DATALIB_DAG_STEP", STEP)
        .args(["run", "ingest", "slack"])
        .env("DATALIB_DAG_DATA_ROOT", &root)
        .env("DATALIB_DAG_NOW", "2026-09-21T00:00:00+00:00")
        .env("DATALIB_HTTP_PLAYBACK", &playback)
        // Every replayed request takes this long, so each channel is a
        // distinct stretch of time and the signal lands between two.
        .env("DATALIB_HTTP_PLAYBACK_DELAY_MS", "400")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn datalib-step");
    let pid = child.id();

    // The step's own account of its progress: one `progress_inc` on the
    // step itself per channel finished. The first one is the moment.
    let stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut lines = Vec::new();
        let mut signalled = false;
        for line in BufReader::new(stdout).lines() {
            let line = line.unwrap();
            if !signalled {
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    if v["event"] == "progress_inc" && v["step"] == STEP {
                        // Our own child, still running: we hold its handle.
                        let pid = rustix::process::Pid::from_raw(pid as i32).unwrap();
                        rustix::process::kill_process(pid, signal).unwrap();
                        signalled = true;
                    }
                }
            }
            lines.push(line);
        }
        (lines, signalled)
    });

    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "datalib-step did not exit within 60s of the interrupt"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    let (lines, signalled) = reader.join().unwrap();
    assert!(
        signalled,
        "the step never reported a finished channel:\n{}",
        lines.join("\n")
    );
    assert_eq!(
        status.code(),
        Some(130),
        "exit code; stdout:\n{}",
        lines.join("\n")
    );

    let outcome = lines
        .iter()
        .rev()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["event"] == "outcome")
        .expect("an outcome line");
    assert_eq!(outcome["failure"], "cancelled", "{outcome}");

    // The store is at a commit the run made on its way out, not at the
    // working set the signal found: `finish` ran, and what the walk had
    // done stands. The walk asks for three channels' first pages at once,
    // so the interrupt landed after channel 1 and before the answers of
    // any channel after the third were written.
    let db = root.join("work-slack/ingest/entities.doltlite_db");
    let messages = doltlite(
        &db,
        "SELECT message FROM dolt_log() ORDER BY date DESC LIMIT 1",
    );
    assert!(
        messages[0].starts_with("download work-slack:"),
        "the last commit is the run's own final commit, got {messages:?}"
    );
    let dirty = doltlite(&db, "SELECT count(*) FROM dolt_status");
    assert_eq!(dirty, vec!["0"], "everything the run kept is committed");
    assert_eq!(
        doltlite(
            &db,
            "SELECT status FROM sync_runs ORDER BY run_id DESC LIMIT 1"
        ),
        vec!["partial"],
        "a run told to stop did not read everything, so its row must not say `ok`"
    );
    let channels = doltlite(
        &db,
        "SELECT count(DISTINCT channel_id) FROM dolt_at_messages('HEAD')",
    );
    let n: usize = channels[0].parse().unwrap();
    assert!(
        (1..=3).contains(&n),
        "one channel finished before the signal, and at most the two asked for with it; got {n}"
    );
}
