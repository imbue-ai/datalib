//! Two `datalib-pipeline` invocations on one data root: the second hands its
//! request to the loop the first is running, instead of failing on the
//! lock, and each exits with its own request's outcome. This is how an
//! agent's sync runs while the app's does (`dag/README.md`
//! §"Two locks, two files"). Each step holds until the test writes `go`, so "beside" is
//! observed, not timed.

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn dag_bin() -> String {
    let p = Path::new(&std::env::var("DATALIB_PIPELINE_BIN").expect("DATALIB_PIPELINE_BIN is set"))
        .canonicalize()
        .expect("DATALIB_PIPELINE_BIN");
    p.to_string_lossy().into_owned()
}

fn root_with_two_sources() -> tempfile::TempDir {
    let td = tempfile::tempdir().unwrap();
    let hold = |id: &str| {
        format!(
            "[[steps]]\nid = \"{id}\"\ncommand = \"sh -c 'mkdir -p {id}; touch {id}/started; \
             while [ ! -f go ]; do sleep 0.05; done'\"\n"
        )
    };
    std::fs::write(
        td.path().join("config.toml"),
        format!("{}{}", hold("a/src"), hold("b/src")),
    )
    .unwrap();
    td
}

fn sync(root: &Path, source: &str) -> Child {
    Command::new(dag_bin())
        .arg("sync")
        .arg(root)
        .arg(source)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn datalib-pipeline")
}

fn sync_without_following(root: &Path, source: &str) -> (Option<i32>, String, String) {
    let out = Command::new(dag_bin())
        .arg("sync")
        .arg(root)
        .arg(source)
        .arg("--no-follow")
        .output()
        .expect("run datalib-pipeline sync --no-follow");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn status(root: &Path) -> String {
    let out = Command::new(dag_bin())
        .arg("status")
        .arg(root)
        .output()
        .expect("run datalib-pipeline status");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn wait_for(what: &str, ready: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn finish(child: Child) -> (i32, String) {
    let out = child.wait_with_output().expect("wait");
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    (out.status.code().unwrap_or(-1), stderr)
}

#[test]
fn a_second_sync_joins_the_running_loop_and_runs_beside_the_first() {
    let td = root_with_two_sources();
    let root = td.path();
    let first = sync(root, "a/src");
    wait_for("a to start", || root.join("a/src/started").exists());

    let second = sync(root, "b/src");
    wait_for("b to start while a still runs", || {
        root.join("b/src/started").exists()
    });
    std::fs::write(root.join("go"), "").unwrap();

    let (code, stderr) = finish(second);
    assert_eq!(code, 0, "the second invocation: {stderr}");
    assert!(stderr.contains("following request"), "{stderr}");
    let (code, stderr) = finish(first);
    assert_eq!(code, 0, "the first invocation: {stderr}");
}

/// Each sync's report on stdout is its own request's: the one following
/// another's loop prints its step too, and neither prints the other's.
/// The report was the loop's busy period, so the following sync printed
/// nothing and the first printed both.
#[test]
fn each_sync_reports_the_steps_its_own_request_reached() {
    let td = root_with_two_sources();
    let root = td.path();
    let first = sync(root, "a/src");
    wait_for("a to start", || root.join("a/src/started").exists());
    let second = sync(root, "b/src");
    wait_for("b to start while a still runs", || {
        root.join("b/src/started").exists()
    });
    std::fs::write(root.join("go"), "").unwrap();

    let steps_of = |child: Child| -> Vec<String> {
        let out = child.wait_with_output().expect("wait");
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| l.split_whitespace().take(2).collect::<Vec<_>>().join(" "))
            .collect()
    };
    assert_eq!(steps_of(second), ["b/src succeeded,"]);
    assert_eq!(steps_of(first), ["a/src succeeded,"]);
}

#[test]
fn stopping_the_second_sync_stops_its_request_and_leaves_the_first_alone() {
    let td = root_with_two_sources();
    let root = td.path();
    let first = sync(root, "a/src");
    wait_for("a to start", || root.join("a/src/started").exists());
    let second = sync(root, "b/src");
    wait_for("b to start", || root.join("b/src/started").exists());

    rustix::process::kill_process(
        rustix::process::Pid::from_child(&second),
        rustix::process::Signal::INT,
    )
    .expect("SIGINT the second sync");
    let (code, stderr) = finish(second);
    assert_eq!(code, 130, "a stopped request exits 130: {stderr}");

    std::fs::write(root.join("go"), "").unwrap();
    let (code, stderr) = finish(first);
    assert_eq!(
        code, 0,
        "the first sync is not the one that was stopped: {stderr}"
    );
}

/// `--no-follow` is for a caller that must not hold its request's fate: a
/// signal to a follower stops its request, while one filed this way runs
/// whatever becomes of the process that filed it.
#[test]
fn a_sync_that_does_not_follow_files_its_request_and_exits_while_the_loop_runs_it() {
    let td = root_with_two_sources();
    let root = td.path();
    let first = sync(root, "a/src");
    wait_for("a to start", || root.join("a/src/started").exists());

    let (code, stdout, stderr) = sync_without_following(root, "b/src");
    assert_eq!(code, Some(0), "{stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 1, "stdout is the request id alone: {stdout:?}");
    let id = lines[0];
    assert!(!id.is_empty() && !id.contains(' '), "{stdout:?}");
    assert!(!stderr.contains("following request"), "{stderr}");

    wait_for("b to start, run by the loop the first sync holds", || {
        root.join("b/src/started").exists()
    });
    assert!(
        status(root).contains(&format!("request {id}  ")),
        "{}",
        status(root)
    );

    std::fs::write(root.join("go"), "").unwrap();
    let (code, stderr) = finish(first);
    assert_eq!(code, 0, "the first invocation: {stderr}");
    assert!(status(root).starts_with("idle:"), "{}", status(root));
}

#[test]
fn a_sync_that_does_not_follow_is_refused_when_no_loop_runs() {
    let td = root_with_two_sources();
    let root = td.path();

    let (code, stdout, stderr) = sync_without_following(root, "a/src");

    assert_eq!(code, Some(1), "{stderr}");
    assert_eq!(stdout, "");
    assert!(stderr.contains("no loop is running"), "{stderr}");
    assert!(stderr.contains("datalib-pipeline serve"), "{stderr}");
    assert!(!root.join("a/src/started").exists(), "nothing ran");
    assert!(
        status(root).starts_with("idle:"),
        "nothing was filed: {}",
        status(root)
    );
}
