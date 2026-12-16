//! The steering verbs, each run as its own process the way an agent at a
//! shell runs them: `status`, `stop`, `turn-off`, `turn-on` write a row and
//! return, and the loop — here another `datalib-pipeline` — acts on it.

use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

fn dag_bin() -> String {
    let p = Path::new(&std::env::var("DATALIB_PIPELINE_BIN").expect("DATALIB_PIPELINE_BIN is set"))
        .canonicalize()
        .expect("DATALIB_PIPELINE_BIN");
    p.to_string_lossy().into_owned()
}

/// One source that marks it started and holds until `go` exists.
fn root_with_a_source() -> tempfile::TempDir {
    let td = tempfile::tempdir().unwrap();
    std::fs::write(
        td.path().join("config.toml"),
        "[[steps]]\nid = \"a/src\"\ncommand = \"sh -c 'mkdir -p a/src; touch a/src/started; \
         while [ ! -f go ]; do sleep 0.05; done'\"\n",
    )
    .unwrap();
    td
}

/// `datalib-pipeline <verb> <root> <rest>`, the root named as the
/// directory, the way a person types it.
fn dag(root: &Path, args: &[&str]) -> Output {
    let (verb, rest) = args.split_first().expect("a verb");
    Command::new(dag_bin())
        .arg(verb)
        .arg(root)
        .args(rest)
        .output()
        .expect("run datalib-pipeline")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn wait_for(what: &str, ready: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A config that is not there yet points at the command that writes one,
/// and that command writes one a sync can then read.
#[test]
fn a_missing_config_names_init_and_init_makes_one() {
    let td = tempfile::tempdir().unwrap();
    let root = td.path().join("lib");
    let out = dag(&root, &["check"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(&format!("`datalib-pipeline init {}`", root.display())),
        "{err}"
    );
    let out = dag(&root, &["status"]);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("datalib-pipeline init"),
        "{out:?}"
    );

    let out = Command::new(dag_bin())
        .arg("init")
        .arg(&root)
        .output()
        .expect("run datalib-pipeline init");
    assert!(out.status.success(), "{out:?}");
    let out = Command::new(dag_bin())
        .arg("check")
        .arg(root.join("config.toml"))
        .output()
        .expect("run datalib-pipeline check");
    assert!(out.status.success(), "{out:?}");
}

/// Agents waited for an idle root with `status | grep -q running`, and the
/// idle line said "nothing running", so the wait never ended.
#[test]
fn an_idle_status_says_so_without_naming_a_line_kind() {
    let td = root_with_a_source();
    let out = dag(td.path(), &["status"]);
    assert!(out.status.success(), "{out:?}");
    let status = stdout(&out);
    assert_eq!(
        status.trim(),
        "idle: no open requests, no steps turned off, nothing owed",
        "{out:?}"
    );
    assert!(!status.contains("running"), "{status}");
}

#[test]
fn a_source_turned_off_does_not_run_until_it_is_turned_on() {
    let td = root_with_a_source();
    let root = td.path();
    std::fs::write(root.join("go"), "").unwrap();

    let out = dag(root, &["turn-off", "a/src", "--by", "claude"]);
    assert!(out.status.success(), "{out:?}");
    assert!(
        stdout(&dag(root, &["status"])).contains("off a/src  by claude"),
        "status names the step turned off and who did it"
    );

    let out = dag(root, &["sync", "a/src"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(
        !root.join("a/src/started").exists(),
        "a step turned off ran"
    );

    let out = dag(root, &["turn-on", "a/src"]);
    assert!(
        stdout(&out).contains("which claude had turned off"),
        "{out:?}"
    );
    let out = dag(root, &["sync", "a/src"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(root.join("a/src/started").exists(), "turned on, it runs");
}

#[test]
fn a_sync_is_stopped_from_another_shell_by_its_request_id() {
    let td = root_with_a_source();
    let root = td.path();
    let sync: Child = Command::new(dag_bin())
        .arg("sync")
        .arg(root.join("config.toml"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn the sync");
    wait_for("the source to start", || {
        root.join("a/src/started").exists()
    });

    let status = stdout(&dag(root, &["status"]));
    let id = status
        .lines()
        .find_map(|l| l.strip_prefix("request "))
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or_else(|| panic!("no open request in: {status}"))
        .to_string();

    let out = dag(root, &["stop", &id, "--by", "claude"]);
    assert!(stdout(&out).contains("asked request"), "{out:?}");
    let done = sync.wait_with_output().expect("wait for the sync");
    assert_eq!(done.status.code(), Some(130), "{done:?}");
    assert!(
        stdout(&dag(root, &["stop", &id])).contains("already over: stopped"),
        "a second stop says what became of it"
    );
}

/// A sync that ended short left what its step still owed in nothing a
/// person could read: the runner empties a step's queue as it ends.
/// `status` names it, as of the run that left it, until the step's next
/// run ends owing nothing.
#[test]
fn status_says_what_a_step_at_rest_still_owes() {
    let td = tempfile::tempdir().unwrap();
    let root = td.path();
    std::fs::write(
        root.join("src.sh"),
        r#"mkdir -p a/src
if [ -f second ]; then
  echo '{"event":"progress_length","step":"me","total":3}'
  echo '{"event":"progress_inc","step":"me","delta":3}'
else
  echo '{"event":"progress_length","step":"me","total":9}'
  echo '{"event":"progress_inc","step":"me","delta":2}'
  exit 1
fi
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("config.toml"),
        "[[steps]]\nid = \"a/src\"\ncommand = \"sh src.sh\"\n",
    )
    .unwrap();

    let out = dag(root, &["sync", "a/src"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let status = stdout(&dag(root, &["status"]));
    assert!(
        status
            .lines()
            .any(|l| l.starts_with("owed a/src  7  as of invocation ")),
        "{status}"
    );

    std::fs::write(root.join("second"), "").unwrap();
    let out = dag(root, &["sync", "a/src"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let status = stdout(&dag(root, &["status"]));
    assert_eq!(
        status.trim(),
        "idle: no open requests, no steps turned off, nothing owed"
    );
}

#[test]
fn a_verb_on_a_step_the_config_lacks_says_which_steps_it_has() {
    let td = root_with_a_source();
    let out = dag(td.path(), &["turn-off", "b/src"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("its steps: a/src"),
        "{out:?}"
    );
}

/// A config entry the loader dropped, an undeclared lock here, did not
/// run. `compact` and `reset` printed the reason on stderr and
/// exited 0 all the same, so a script or a test reading the exit code took
/// it for a pass that covered everything. Every verb that runs the loop
/// now ends saying how many entries were dropped and exits 2, after doing
/// the rest.
#[test]
fn a_dropped_config_entry_fails_every_verb_that_runs_the_loop() {
    let td = tempfile::tempdir().unwrap();
    let root = td.path();
    std::fs::write(
        root.join("config.toml"),
        "[[steps]]\nid = \"a/src\"\ncommand = \"sh -c 'mkdir -p a/src && touch a/src/ran'\"\n\n\
         [[steps]]\nid = \"b/src\"\ncommand = \"true\"\nlocks = [\"undeclared\"]\n",
    )
    .unwrap();

    for verb in [&["sync"][..], &["compact"], &["reset", "a/src"]] {
        let out = dag(root, verb);
        assert_eq!(out.status.code(), Some(2), "{verb:?}: {out:?}");
        assert!(
            stdout(&out).contains("1 config entry was dropped and did not run"),
            "{verb:?}: {out:?}"
        );
        if verb == ["sync"] {
            assert!(
                root.join("a/src/ran").exists(),
                "the rest of the config still ran"
            );
        }
    }
}

/// `check --stdin --json` is how the app checks an edit before it saves
/// it: the text on stdin is checked as the root's config, the file on
/// disk is not read, and each step's `--check` answer comes back under
/// `params` at the line it names.
#[test]
fn check_reads_the_text_on_stdin_and_prints_what_the_steps_said_as_json() {
    use std::io::Write;

    let td = root_with_a_source();
    let root = td.path();
    std::fs::write(
        root.join("step.sh"),
        "[ \"$1\" = --check ] || exit 9\necho 'unknown field `staton`' >&2\nexit 1\n",
    )
    .unwrap();
    let edit = "[[programs]]\ncommand = \"sh\"\nverbs = [\"check\"]\n\n\
                [[steps]]\nid = \"weather/ingest\"\ncommand = \"sh step.sh\"\n\
                [steps.params]\nstaton = \"KSFO\"\n";
    let mut child = Command::new(dag_bin())
        .arg("check")
        .arg(root)
        .args(["--stdin", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run datalib-pipeline check");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(edit.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(2),
        "a refusal fails the check: {out:?}"
    );
    let printed: serde_json::Value = serde_json::from_slice(&out.stdout).expect("JSON");
    assert_eq!(printed["config"], serde_json::json!([]), "{printed}");
    let params = printed["params"].as_array().expect("params");
    assert_eq!(
        params.len(),
        1,
        "only the edit's step was checked: {printed}"
    );
    assert_eq!(params[0]["severity"], "rejected", "{printed}");
    assert_eq!(params[0]["entry"]["id"], "weather/ingest", "{printed}");
    assert_eq!(params[0]["line"], 9, "at the key it names: {printed}");
}
