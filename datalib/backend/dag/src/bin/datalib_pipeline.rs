//! `datalib-pipeline` — run a DAG config file (see `datalib_config` for
//! the schema).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use clap::{CommandFactory, FromArgMatches};

// `DATALIB_VERSION` is `git describe` at build time under Bazel
// release stamping (see BUILD.bazel `rustc_env_files`); dev builds and
// cargo builds see the unsubstituted placeholder / nothing, rendered
// as "dev".
const VERSION_RESOLVED: &str = {
    let raw = match option_env!("DATALIB_VERSION") {
        Some(r) => r,
        None => "",
    };
    if raw.is_empty() || raw.as_bytes()[0] == b'{' {
        "dev"
    } else {
        raw
    }
};
use datalib_dag::subprocess::Shrink;
use datalib_dag::{subprocess, NdjsonSink};
use datalib_pipeline_cli::cli::{Cli, Verb};
use datalib_source_common::byte_size::human_bytes;
use datalib_step_graph::config_check;
use datalib_supervisor_store::store::{JobKind, RequestOutcome, Store};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// After the parent is gone — or the terminal is — how long the steps
/// get to checkpoint on their SIGINT before they are killed: the grace a
/// stopped step gets anywhere. Used where no second signal is coming, so
/// the runner has to escalate on its own.
const PARENT_GONE_GRACE: std::time::Duration = datalib_dag::step::STOP_GRACE;

/// The two signals besides Ctrl-C that stop the runner: SIGTERM, and
/// SIGHUP, which says the terminal is gone. On Windows, Ctrl-Break and
/// the console window closing.
#[cfg(unix)]
fn stop_signals() -> (tokio::signal::unix::Signal, tokio::signal::unix::Signal) {
    use tokio::signal::unix::{signal, SignalKind};
    (
        signal(SignalKind::terminate()).expect("install SIGTERM handler"),
        signal(SignalKind::hangup()).expect("install SIGHUP handler"),
    )
}

#[cfg(windows)]
fn stop_signals() -> (
    tokio::signal::windows::CtrlBreak,
    tokio::signal::windows::CtrlClose,
) {
    (
        tokio::signal::windows::ctrl_break().expect("install the Ctrl-Break handler"),
        tokio::signal::windows::ctrl_close().expect("install the console-close handler"),
    )
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    datalib_sql_work::install();
    // First, so a spawner that asked for the watch and forgot the pipe
    // is refused before the runner lock is taken. A loop whose spawner is
    // gone has nobody left to report to, and holds a lock the next one
    // is waiting on.
    // Every way this process is told to stop goes through the round's
    // stop, so a stopped round starts nothing new while it winds down.
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let stop_tx = Arc::new(stop_tx);
    let parent_stop = stop_tx.clone();
    datalib_parent_watch::exit_with_parent(move || {
        datalib_parent_watch::report("datalib-pipeline: parent gone; stopping the round");
        let _ = parent_stop.send(true);
        std::thread::sleep(PARENT_GONE_GRACE);
        datalib_parent_watch::report(
            "datalib-pipeline: steps still running after the grace, exiting",
        );
        subprocess::kill_children();
        std::process::exit(130);
    })
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    let parsed = Cli::command()
        .version(VERSION_RESOLVED)
        .try_get_matches()
        .and_then(|m| Cli::from_arg_matches(&m));
    let cli = match parsed {
        Ok(cli) => cli,
        Err(e) => {
            // clap's own exit code for a usage error is 2, which here
            // means a sync failed; a command line that does not parse is
            // a setup error, 1.
            let _ = e.print();
            std::process::exit(if e.use_stderr() { 1 } else { 0 });
        }
    };
    let (config_path, sync_only, reset, shrink, by, run, request_id, no_follow) = match cli.verb {
        Verb::Serve { root, run } => {
            return serve(
                &datalib_pipeline_cli::cli::config_path(&root),
                run,
                &stop_tx,
                stop_rx,
            )
            .await;
        }
        Verb::Check {
            root,
            stdin,
            json,
            binary_dir,
        } => return check(&root, stdin, json, binary_dir.as_deref()).await,
        Verb::Sync {
            root,
            steps,
            by,
            run,
            request_id,
            no_follow,
        } => (root, steps, vec![], None, by, run, request_id, no_follow),
        Verb::Reset {
            root,
            steps,
            run,
            request_id,
        } => (
            root,
            vec![],
            steps,
            None,
            String::new(),
            run,
            request_id,
            false,
        ),
        Verb::Compact {
            root,
            drop_old_versions_on_derived_data,
            run,
            request_id,
        } => {
            let how = if drop_old_versions_on_derived_data {
                Shrink::Compact
            } else {
                Shrink::Collect
            };
            (
                root,
                vec![],
                vec![],
                Some(how),
                String::new(),
                run,
                request_id,
                false,
            )
        }
        verb => return run_verb(verb).await,
    };
    let datalib_pipeline_cli::cli::StepArgs {
        binary_dir,
        parallelism,
        now,
    } = run;
    let config_path = datalib_pipeline_cli::cli::config_path(&config_path);
    let trimmed = |ids: Vec<String>| -> Vec<String> {
        ids.into_iter().map(|s| s.trim().to_string()).collect()
    };
    let sync_only = trimmed(sync_only);
    let reset = trimmed(reset);

    let (checked, data_root) = load_config(&config_path)?;

    // Say what is wrong before doing anything. Printed to stderr, where
    // `check` prints it too, so neither mixes it into the per-step report
    // on stdout.
    if !checked.is_clean() {
        #[allow(clippy::disallowed_macros)]
        {
            eprintln!("{}", checked.render(&config_path));
        }
    }
    if checked.is_fatal() {
        // Nothing loaded, so there is nothing to run and nothing more
        // to say. Exit 1: a setup error, the same as an unreadable
        // file, because that is what it is.
        bail!(
            "{} is not a config: nothing in it could be read",
            config_path.display()
        );
    }
    let dropped_entries = checked.dropped();
    let cfg = checked.cfg;
    let graph = checked.graph.map_run(datalib_dag::StepRun::Subprocess);

    if let Some(id) = sync_only
        .iter()
        .chain(&reset)
        .find(|id| !graph.by_id.contains_key(*id))
    {
        let mut known: Vec<&str> = graph.steps.iter().map(|s| s.id.as_str()).collect();
        known.sort();
        bail!(
            "no step {id:?} in this config; its steps: {}",
            known.join(", ")
        );
    }

    // Cancellation. The first SIGINT/SIGTERM asks for *this* request to
    // stop — the loop may be running other people's too — and the loop
    // interrupts its steps (SIGINT on each process group), which stop at
    // their next consistent point (`step_protocol.md` § Signals). A second
    // signal gives up waiting and exits hard, taking the steps with it.
    // A reset or a freeing of disk space cannot be asked to stop; the
    // first signal stops the loop this process runs, if it runs one.
    //
    // SIGHUP is not one of those two. It says the terminal is gone, so
    // there is nobody left to send a second signal and waiting for one
    // would wait forever — the runner escalates on its own timer, the
    // same one it uses when its parent dies. It has to: a step is in a
    // process group of its own, so the kernel's SIGHUP to the
    // foreground group does not reach it.
    let (ask_tx, ask_rx) = tokio::sync::watch::channel(false);
    {
        let stop_tx = stop_tx.clone();
        tokio::spawn(async move {
            let (mut sigterm, mut sighup) = stop_signals();
            let mut interrupts = 0u32;
            loop {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = sigterm.recv() => {}
                    _ = sighup.recv() => {
                        datalib_parent_watch::report(
                            "datalib-pipeline: terminal hung up; stopping the round",
                        );
                        let _ = stop_tx.send(true);
                        // Async, so the runtime keeps draining what the
                        // steps say while they stop.
                        tokio::time::sleep(PARENT_GONE_GRACE).await;
                        datalib_parent_watch::report(
                            "datalib-pipeline: steps still running after the grace, exiting",
                        );
                        subprocess::kill_children();
                        std::process::exit(130);
                    }
                }
                interrupts += 1;
                if interrupts >= 2 {
                    subprocess::kill_children();
                    std::process::exit(130);
                }
                let _ = ask_tx.send(true);
            }
        });
    }

    std::fs::create_dir_all(&data_root)
        .with_context(|| format!("create data_root {}", data_root.display()))?;
    // Checked before the request is written: a request nobody follows and
    // no loop runs would sit open until some later loop found it.
    if no_follow && !datalib_supervisor_store::lock::runner_is_held(&data_root) {
        bail!(
            "no loop is running on {}, so nothing would run the request: \
             drop --no-follow to run it here, or start one with `datalib-pipeline serve {}`",
            data_root.display(),
            config_path.display()
        );
    }
    let store = Store::open(&data_root).await?;

    // What this invocation asks of the loop, written where every client
    // writes: a request, or a job.
    let shrinking: Option<HashMap<String, u64>> = shrink.map(|how| {
        graph
            .steps
            .iter()
            .filter(|spec| spec.takes(how.verb()))
            .map(|spec| (spec.id.clone(), tree_bytes(&data_root.join(&spec.id))))
            .collect()
    });
    let own = if let Some(how) = shrink {
        let kind = match how {
            Shrink::Compact => JobKind::Compact,
            Shrink::Collect => JobKind::Collect,
        };
        Own::Job(
            store
                .open_job_as(request_id.as_deref(), kind, &[], CLI_OPENER)
                .await?,
        )
    } else if !reset.is_empty() {
        Own::Job(
            store
                .open_job_as(request_id.as_deref(), JobKind::Reset, &reset, CLI_OPENER)
                .await?,
        )
    } else {
        let roots: Vec<String> = if sync_only.is_empty() {
            graph
                .ids_without_inputs()
                .into_iter()
                .map(str::to_string)
                .collect()
        } else {
            sync_only.clone()
        };
        Own::Request(
            store
                .open_request_as(request_id.as_deref(), &roots, &by)
                .await?,
        )
    };
    if no_follow {
        if let Own::Request(id) = &own {
            #[allow(clippy::disallowed_macros)]
            {
                println!("{id}");
            }
        }
        store.close().await;
        std::process::exit(0);
    }
    {
        // The stop goes through the store, like a stop from anywhere else.
        let (root, own, by, stop) = (data_root.clone(), own.clone(), by.clone(), stop_tx.clone());
        let mut ask = ask_rx;
        tokio::spawn(async move {
            if ask.wait_for(|asked| *asked).await.is_ok() {
                match own {
                    Own::Request(id) => {
                        if let Ok(s) = Store::open(&root).await {
                            let _ = s.request_stop(&id, &by).await;
                            s.close().await;
                        }
                    }
                    Own::Job(_) => {
                        let _ = stop.send(true);
                    }
                }
            }
        });
    }

    match follow_or_lock(&data_root, &store, &own).await? {
        Taken::Closed => {}
        Taken::Lock(_lock) => {
            let opts = datalib_dag::supervisor::serve::ServeOptions {
                root: data_root.clone(),
                binary_dir,
                now,
                parallelism: parallelism.map(|n| n.get()),
                events: Some(Arc::new(NdjsonSink::new(std::io::stderr()))),
                config: Some(config_path.clone()),
            };
            let _log = log_to_the_run_store(&data_root, Some(&cfg));
            datalib_dag::supervisor::serve::run_until_idle(&opts, &store, stop_rx)
                .await
                .map_err(|why| anyhow::anyhow!("{why}"))?
        }
    };
    say_how_the_prepare_pass_went(&store, &graph, &data_root).await?;

    #[allow(clippy::disallowed_macros)]
    let code = match own {
        Own::Request(own) => {
            // What the request did, as the loop that served it recorded it,
            // in the order the steps run.
            let order: std::collections::HashMap<&str, usize> = graph
                .topo
                .iter()
                .enumerate()
                .map(|(at, &i)| (graph.steps[i].id.as_str(), at))
                .collect();
            let mut steps = store.request_steps(&own).await?;
            steps.sort_by_key(|s| order.get(s.step.as_str()).copied().unwrap_or(usize::MAX));
            for s in &steps {
                println!("{}", s.line());
            }
            // Still open only when the loop was stopped under it: a
            // request nobody is waiting on must not be left for the next
            // loop.
            let outcome = match store.request(&own).await?.and_then(|r| r.closed) {
                Some(outcome) => outcome,
                None => {
                    store
                        .close_request(&own, RequestOutcome::Stopped, None)
                        .await?;
                    Some(RequestOutcome::Stopped)
                }
            };
            exit_code(outcome)
        }
        Own::Job(id) => {
            let error = match store.job(&id).await?.and_then(|j| j.closed) {
                Some(error) => error,
                // The loop was stopped before it got to it: the job stays
                // for the next loop, as one written from anywhere does.
                None => Some("not done yet: the loop was stopped first".to_string()),
            };
            let steps_failed = match shrinking {
                Some(before) => say_what_was_given_back(&store, &id, &data_root, &before).await?,
                None => false,
            };
            if let Some(why) = &error {
                println!("{why}");
            }
            if error.is_some() || steps_failed {
                2
            } else {
                0
            }
        }
    };
    // A dropped config entry is reported here as well as before the run,
    // because the report above is the thing a person actually reads at
    // the end, and an entry that was dropped has no row in it: silence
    // would read as "everything ran", and a script checking the exit code
    // would hear the same.
    #[allow(clippy::disallowed_macros)]
    if dropped_entries > 0 {
        println!(
            "\n{dropped_entries} config entr{} dropped and did not run; \
             see the diagnostics above, or run `datalib-pipeline check {}`",
            if dropped_entries == 1 {
                "y was"
            } else {
                "ies were"
            },
            config_path.display()
        );
    }
    store.close().await;
    std::process::exit(with_dropped(code, dropped_entries));
}

/// Who opens the jobs a `datalib-pipeline` verb writes.
const CLI_OPENER: &str = "datalib-pipeline";

/// What this invocation wrote to the store.
#[derive(Clone)]
enum Own {
    Request(String),
    Job(String),
}

enum Taken {
    /// This process runs the loop.
    Lock(datalib_supervisor_store::lock::RunnerLock),
    /// Another process ran it, and what this invocation wrote is done.
    Closed,
}

/// Take the loop, or follow what this invocation wrote while someone else
/// runs it. The lock is tried again on every announcement, not just once:
/// the loop that was running may end between our look and our row
/// landing, and then nobody is left to serve it but us. Its release is
/// announced.
async fn follow_or_lock(data_root: &Path, store: &Store, own: &Own) -> Result<Taken> {
    let mut listener = datalib_supervisor_store::announce::Listener::new(store, "datalib-pipeline");
    let mut announced = false;
    let (what, id) = match own {
        Own::Request(id) => ("request", id),
        Own::Job(id) => ("job", id),
    };
    loop {
        match datalib_supervisor_store::lock::try_acquire_runner(data_root) {
            Ok(lock) => return Ok(Taken::Lock(lock)),
            Err(e) if e.is_held() => {
                if !announced {
                    announced = true;
                    #[allow(clippy::disallowed_macros)]
                    {
                        eprintln!(
                            "datalib-pipeline: the loop on {} is already running{}; \
                             following {what} {id} there",
                            data_root.display(),
                            e.holder().map(|h| format!(" ({h})")).unwrap_or_default()
                        );
                    }
                }
                let closed = match own {
                    Own::Request(id) => store.request(id).await?.and_then(|r| r.closed).map(|o| {
                        o.map(RequestOutcome::as_str)
                            .unwrap_or("closed")
                            .to_string()
                    }),
                    Own::Job(id) => store
                        .job(id)
                        .await?
                        .and_then(|j| j.closed)
                        .map(|e| e.map_or("done".to_string(), |why| format!("not done: {why}"))),
                };
                if let Some(said) = closed {
                    // On stderr: stdout is the report, one line a step.
                    #[allow(clippy::disallowed_macros)]
                    {
                        eprintln!("datalib-pipeline: {what} {id}: {said}");
                    }
                    return Ok(Taken::Closed);
                }
                listener.next().await;
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// The steps the last prepare pass could not prepare, one line each on
/// stderr; and while the upgrade it began is not over and nothing re-runs
/// what it marked, the command that finishes it.
async fn say_how_the_prepare_pass_went(
    store: &Store,
    graph: &datalib_dag::Graph,
    data_root: &Path,
) -> Result<()> {
    use datalib_dag::supervisor::{serve::UPGRADE_REQUESTER, upgrade};
    let Some(job) = store.latest_prepare_since("").await? else {
        return Ok(());
    };
    #[allow(clippy::disallowed_macros)]
    for row in store.job_steps(&job.id).await? {
        if let Some(error) = &row.error {
            eprintln!("datalib-pipeline: could not prepare {}: {error}", row.step);
        }
    }
    let open = store.open_requests().await?;
    if job.closed.is_some() || open.iter().any(|r| r.opened_by == UPGRADE_REQUESTER) {
        return Ok(());
    }
    let owed = store.load_state().await?.rerun_offer(graph.ids());
    #[allow(clippy::disallowed_macros)]
    if let Some(said) = upgrade::unfinished(data_root, &owed) {
        eprintln!("datalib-pipeline: {said}");
    }
    Ok(())
}

/// `compact`'s lines: one per step whose tree it shrank, measured
/// from outside as directories since the runner never opens a step's
/// store, and one per step that could not. `true` when some step could
/// not.
async fn say_what_was_given_back(
    store: &Store,
    job: &str,
    data_root: &Path,
    before: &HashMap<String, u64>,
) -> Result<bool> {
    let mut failed = false;
    let (mut was, mut is) = (0, 0);
    #[allow(clippy::disallowed_macros)]
    for row in store.job_steps(job).await? {
        match &row.error {
            None => {
                let from = before.get(&row.step).copied().unwrap_or(0);
                let to = tree_bytes(&data_root.join(&row.step));
                if to < from {
                    println!(
                        "{:<40} {} → {}",
                        row.step,
                        human_bytes(from),
                        human_bytes(to)
                    );
                    (was, is) = (was + from, is + to);
                }
            }
            Some(error) => {
                failed = true;
                println!("{:<40} could not shrink: {error}", row.step);
            }
        }
    }
    #[allow(clippy::disallowed_macros)]
    {
        if was == 0 {
            println!("nothing to give back");
        } else {
            println!(
                "{:<40} {} → {}",
                "in all",
                human_bytes(was),
                human_bytes(is)
            );
        }
    }
    Ok(failed)
}

/// The runner's own `tracing` lines, to the run store as a `dag` process
/// outside any run. stderr is the event stream, which a fmt layer would
/// interleave prose into; the lines go to the store alone. The writer it
/// returns flushes as it is dropped.
fn log_to_the_run_store(
    data_root: &Path,
    cfg: Option<&datalib_config::DagConfig>,
) -> Option<Arc<datalib_runs::ProcessLogWriter>> {
    let commit = datalib_runs::git_hash_and_origin();
    let retention = cfg
        .and_then(|c| c.run_history)
        .map(|h| h.retention())
        .unwrap_or_default();
    let log = datalib_runs::ProcessLogWriter::start(
        data_root,
        datalib_runs::Process::Dag,
        commit.as_ref().map(|(hash, _)| hash.clone()),
        retention,
    )
    .map(Arc::new);
    let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| {
        cfg.map(|c| c.log_filter())
            .unwrap_or_else(|| datalib_runs::filter_at(datalib_runs::DEFAULT_LEVEL))
    });
    let _ = tracing_subscriber::registry()
        .with(tracing_subscriber::EnvFilter::new(&filter))
        .with(
            log.as_ref()
                .map(|w| datalib_runs::StoreLayer::new(Arc::downgrade(w))),
        )
        .try_init();
    datalib_runs::log_build_commit(commit.as_ref());
    log
}

/// The bytes of every file under `dir`, links not followed; 0 for one
/// that is not there.
fn tree_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => tree_bytes(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map(|m| m.len()).unwrap_or(0),
            _ => 0,
        })
        .sum()
}

fn exit_code(outcome: Option<RequestOutcome>) -> i32 {
    match outcome {
        Some(RequestOutcome::Done) => 0,
        Some(RequestOutcome::Stopped) => 130,
        _ => 2,
    }
}

/// A verb that did everything else it was asked still exits 2 when a
/// config entry was dropped: part of what the config names never ran.
fn with_dropped(code: i32, dropped_entries: usize) -> i32 {
    match (code, dropped_entries) {
        (0, 1..) => 2,
        _ => code,
    }
}

/// `datalib-pipeline serve`: the loop until a signal stops it. Its events go
/// to stderr as NDJSON, its own log lines to the run store as a `dag`
/// process outside any run. A root with no config yet, or one it cannot
/// read, is served all the same: the loop runs nothing until the file
/// holds a config, the way the app's first-run screen needs.
async fn serve(
    config_path: &Path,
    run: datalib_pipeline_cli::cli::StepArgs,
    stop_tx: &Arc<tokio::sync::watch::Sender<bool>>,
    stop_rx: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let (checked, data_root) = if config_path.is_file() {
        let (checked, data_root) = load_config(config_path)?;
        (Some(checked).filter(|c| !c.is_fatal()), data_root)
    } else {
        let dir = config_path
            .parent()
            .filter(|p| p.is_dir())
            .with_context(|| format!("{} is not in a directory", config_path.display()))?;
        (None, std::path::absolute(dir)?)
    };
    std::fs::create_dir_all(&data_root)
        .with_context(|| format!("create data_root {}", data_root.display()))?;

    let log = log_to_the_run_store(&data_root, checked.as_ref().map(|c| &c.cfg));

    let events = Arc::new(std::sync::Mutex::new(std::io::stderr()));
    let emit: datalib_dag::supervisor::serve::Emit = Arc::new(move |event| {
        let mut w = events.lock().unwrap_or_else(|e| e.into_inner());
        // Best-effort, as every event stream here: a parent that stopped
        // reading costs it the news, not the loop.
        if serde_json::to_writer(&mut *w, &event).is_ok() {
            let _ = std::io::Write::write_all(&mut *w, b"\n");
            let _ = std::io::Write::flush(&mut *w);
        }
    });
    {
        let (emit, runs) = (emit.clone(), datalib_runs::runs_path(&data_root));
        datalib_runs::after_every_write(move |store| {
            if store == runs {
                emit(datalib_supervisor_store::serve_event::ServeEvent::RunStoreWritten);
            }
        });
    }

    // The first SIGINT or SIGTERM stops the loop as the app's shutdown
    // does: steps interrupted, requests left open. A second exits at once.
    let stop = stop_tx.clone();
    tokio::spawn(async move {
        let (mut sigterm, mut sighup) = stop_signals();
        let mut signals = 0u32;
        loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = sigterm.recv() => {}
                _ = sighup.recv() => {
                    // No terminal is left to send a second signal.
                    let _ = stop.send(true);
                    tokio::time::sleep(PARENT_GONE_GRACE).await;
                    subprocess::kill_children();
                    std::process::exit(130);
                }
            }
            signals += 1;
            if signals >= 2 {
                subprocess::kill_children();
                std::process::exit(130);
            }
            let _ = stop.send(true);
        }
    });

    let opts = datalib_dag::supervisor::serve::ServeOptions {
        root: data_root,
        binary_dir: run.binary_dir,
        now: run.now,
        parallelism: run.parallelism.map(|n| n.get()),
        events: None,
        config: Some(config_path.to_path_buf()),
    };
    datalib_dag::supervisor::serve::run(&opts, emit, stop_rx).await;
    if let Some(log) = log {
        log.flush().await;
    }
    Ok(())
}

async fn run_verb(verb: Verb) -> Result<()> {
    let root = match &verb {
        Verb::Init { data_root } => return init(data_root),
        Verb::Status { root }
        | Verb::Stop { root, .. }
        | Verb::TurnOff { root, .. }
        | Verb::TurnOn { root, .. } => root,
        Verb::Check { .. }
        | Verb::Sync { .. }
        | Verb::Reset { .. }
        | Verb::Compact { .. }
        | Verb::Serve { .. } => unreachable!("main runs these itself"),
    };
    let config_path = datalib_pipeline_cli::cli::config_path(root);
    let config_path = config_path.as_path();
    let (checked, data_root) = load_config(config_path)?;
    if checked.is_fatal() {
        bail!(
            "{} is not a config: nothing in it could be read",
            config_path.display()
        );
    }
    let store = Store::open(&data_root).await?;
    let said = match &verb {
        Verb::Status { .. } => status_lines(&store, &data_root).await?,
        Verb::Stop {
            request_id: id, by, ..
        } => match store.request(id).await?.map(|r| r.closed) {
            None => bail!("no request {id} in {}", data_root.display()),
            Some(Some(outcome)) => vec![format!(
                "request {id} is already over: {}",
                outcome.map(RequestOutcome::as_str).unwrap_or("closed")
            )],
            Some(None) => {
                store.request_stop(id, by).await?;
                vec![format!("asked request {id} to stop")]
            }
        },
        Verb::TurnOff { step, by, .. } => {
            if !checked.graph.by_id.contains_key(step) {
                let mut ids: Vec<&str> = checked.graph.by_id.keys().map(String::as_str).collect();
                ids.sort();
                bail!(
                    "no step {step:?} in this config; its steps: {}",
                    ids.join(", ")
                );
            }
            match store.turned_off().await?.get(step) {
                Some(who) => vec![format!("{step} is already off, turned off by {who}")],
                None => {
                    store.turn_off(step, by).await?;
                    vec![format!("turned off {step}")]
                }
            }
        }
        Verb::Init { .. }
        | Verb::Check { .. }
        | Verb::Sync { .. }
        | Verb::Reset { .. }
        | Verb::Compact { .. }
        | Verb::Serve { .. } => unreachable!("returned above"),
        Verb::TurnOn { step, .. } => match store.turned_off().await?.get(step) {
            None => vec![format!("{step} was not off")],
            Some(who) => {
                store.turn_on(step).await?;
                vec![format!("turned on {step}, which {who} had turned off")]
            }
        },
    };
    store.close().await;
    #[allow(clippy::disallowed_macros)]
    for line in said {
        println!("{line}");
    }
    Ok(())
}

/// `datalib-pipeline check`: what is wrong with the config, and what each
/// step whose program takes `--check` says of its params, run with
/// `--check` appended, as the app's save does. A refusal fails the check
/// like a dropped entry does; a warning drops nothing and does not.
async fn check(root: &Path, from_stdin: bool, json: bool, binary_dir: Option<&Path>) -> Result<()> {
    let config_path = datalib_pipeline_cli::cli::config_path(root);
    let (checked, data_root) = if from_stdin {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
            .context("read the config from stdin")?;
        let checked = config_check::check_text(&text);
        let data_root = datalib_config::data_root_of(&config_path, &checked.cfg);
        (checked, data_root)
    } else {
        load_config(&config_path)?
    };
    let asked = if checked.is_fatal() {
        Vec::new()
    } else {
        datalib_dag::check::check_params(&checked, &data_root, binary_dir).await
    };
    let refused = asked.iter().any(|d| d.severity.drops_the_entry());
    let code = if checked.is_fatal() {
        1
    } else if checked.nothing_dropped() && !refused {
        0
    } else {
        2
    };
    #[allow(clippy::disallowed_macros)]
    {
        if json {
            println!(
                "{}",
                serde_json::json!({ "config": checked.diagnostics, "params": asked })
            );
        } else {
            if !checked.is_clean() {
                eprintln!("{}", checked.render(&config_path));
            }
            if checked.is_fatal() {
                bail!(
                    "{} is not a config: nothing in it could be read",
                    config_path.display()
                );
            }
            for d in &asked {
                eprintln!("{}", d.render(&config_path, &checked.text));
            }
            println!(
                "{}: {} step(s), {} applet(s){}",
                config_path.display(),
                checked.cfg.steps.len(),
                checked.cfg.applets.len(),
                match checked.dropped() {
                    0 => String::new(),
                    n => format!(", {n} entr{} dropped", if n == 1 { "y" } else { "ies" }),
                },
            );
            for line in config_check::expansion_lines(&checked.expansions) {
                println!("{line}");
            }
        }
    }
    std::process::exit(code);
}

/// A config that is not there is most often a root not set up yet, so
/// the error names the command that sets one up.
fn load_config(path: &Path) -> Result<(config_check::ConfigCheck, std::path::PathBuf)> {
    if !path.exists() {
        let root = match (path.file_name(), path.parent()) {
            (Some(name), Some(dir)) if name == datalib_config::CONFIG_FILE_NAME => {
                dir.display().to_string()
            }
            _ => "<data_root>".to_string(),
        };
        bail!(
            "{} does not exist. `datalib-pipeline init {root}` writes a starter config there.",
            path.display()
        );
    }
    config_check::load_graded(path)
}

#[allow(clippy::disallowed_macros)]
fn init(data_root: &Path) -> Result<()> {
    let path = datalib_config::root_config_path(data_root);
    if datalib_pipeline_cli::starter::write_starter_config(data_root)
        .with_context(|| format!("write {}", path.display()))?
    {
        println!("wrote a config with no steps yet: {}", path.display());
    } else {
        println!("{} already exists; left as it is", path.display());
    }
    Ok(())
}

/// What `status` prints when there is nothing to list. It starts with none
/// of the other lines' first words, and never says "running": agents waited
/// with `grep -q running`, which matched the idle line and looped forever.
const IDLE: &str = "idle: no open requests, no steps turned off, nothing owed";

/// One line per open request, per step turned off, per step running and
/// per step at rest that still owes work, in a shape a script can split
/// on two spaces.
async fn status_lines(store: &Store, data_root: &Path) -> Result<Vec<String>> {
    let mut lines = Vec::new();
    for r in store.open_requests().await? {
        let stopping = r
            .stop_requested_by
            .map(|who| format!("  stopping (asked by {who})"))
            .unwrap_or_default();
        lines.push(format!(
            "request {}  by {}  roots {}{stopping}",
            r.id,
            r.opened_by,
            r.roots.join(",")
        ));
    }
    for (step, who) in store.turned_off().await? {
        lines.push(format!("off {step}  by {who}"));
    }
    let running = store.running_invocations().await?;
    for inv in &running {
        lines.push(format!(
            "running {}  since {}  invocation {}",
            inv.step, inv.started_at_utc, inv.id
        ));
    }
    // A running step's own queue says what is ahead of it now.
    let at_rest = |step: &str| running.iter().all(|inv| inv.step != step);
    for owed in datalib_runs::latest_metric(data_root, datalib_metrics::OWED).await? {
        if owed.value > 0 && at_rest(&owed.step) {
            lines.push(format!(
                "owed {}  {}  as of {}",
                owed.step, owed.value, owed.reported_in
            ));
        }
    }
    if lines.is_empty() {
        lines.push(IDLE.to_string());
    }
    Ok(lines)
}
