//! Every applet `datalib-applet` serves answers only the gateway. Started
//! as the gateway starts it, each refuses a request that does not carry
//! the secret and answers one that does.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use clap::CommandFactory;

const SECRET: &str = "a-gate-test-secret";
const DEADLINE: Duration = Duration::from_secs(30);

/// Every subcommand but `search` and `tree`, which serve nothing.
fn applets() -> Vec<String> {
    crate::Cli::command()
        .get_subcommands()
        .map(|c| c.get_name().to_string())
        .filter(|name| name != "search" && name != "tree")
        .collect()
}

/// The applet, and the directory its socket is in, removed when it ends.
struct Running {
    child: Child,
    _socket_dir: tempfile::TempDir,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start(
    applet: &str,
    root: &std::path::Path,
    secret_file: &std::path::Path,
) -> (Running, PathBuf) {
    let bin = std::env::var("APPLET_BIN").expect("APPLET_BIN from the BUILD rule");
    // Each applet's own: the search applet refuses a key it does not take.
    let params = match applet {
        "slack" => serde_json::json!({ "tree": root.join("slack/render_markdown") }),
        _ => serde_json::json!({}),
    };
    let dir = tempfile::Builder::new()
        .prefix("datalib-")
        .tempdir_in("/tmp")
        .unwrap();
    let socket = dir.path().join("s");
    let mut child = Command::new(std::fs::canonicalize(bin).expect("the applet binary"))
        .arg(applet)
        .arg("--socket")
        .arg(&socket)
        .env(crate::gate::ENV_SECRET_FILE, secret_file)
        .env(datalib_step_protocol::env::DATALIB_DAG_DATA_ROOT, root)
        .env(
            datalib_step_protocol::env::DATALIB_DAG_PARAMS,
            params.to_string(),
        )
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap_or_else(|e| panic!("start {applet}: {e}"));
    let stdout = child.stdout.take().expect("piped stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if line == "DATALIB_APPLET_READY" {
                let _ = tx.send(());
            }
        }
    });
    let running = Running {
        child,
        _socket_dir: dir,
    };
    rx.recv_timeout(DEADLINE)
        .unwrap_or_else(|_| panic!("{applet} never said it was ready"));
    (running, socket)
}

fn status_of_health(socket: &std::path::Path, secret: Option<&str>) -> (u16, String) {
    let secret = secret
        .map(|s| format!("{}: {s}\r\n", crate::gate::SECRET_HEADER))
        .unwrap_or_default();
    let request =
        format!("GET /health HTTP/1.1\r\nHost: applet\r\n{secret}Connection: close\r\n\r\n");
    // One write: the Slack applet reads a request with one `read`.
    let mut conn = UnixStream::connect(socket).expect("connect");
    conn.write_all(request.as_bytes()).expect("send");
    let mut response = String::new();
    conn.read_to_string(&mut response).expect("read");
    let status = response[9..12].parse().expect("a status code");
    (status, response)
}

/// Taking the gate off the contacts, time-series or photos applet, which
/// each put it on in their own `serve`, failed no test; contacts writes.
#[test]
fn every_applet_refuses_a_request_without_the_gateways_secret() {
    let names = applets();
    assert!(
        names.iter().any(|n| n == "unified_grid_and_search_index"),
        "the applets were not found among the subcommands: {names:?}"
    );
    let root = tempfile::tempdir().unwrap();
    datalib_search_fixture::copy_grid_index(root.path());
    let secret_file = root.path().join("applet-secret");
    datalib_env::secret_file::write(&secret_file, SECRET).unwrap();

    for applet in &names {
        let (_running, socket) = start(applet, root.path(), &secret_file);
        let (status, response) = status_of_health(&socket, None);
        assert_eq!(
            status, 401,
            "{applet} answered without the secret:\n{response}"
        );
        assert!(
            response.ends_with(crate::gate::REFUSAL),
            "{applet}:\n{response}"
        );
        let (status, response) = status_of_health(&socket, Some(SECRET));
        assert_ne!(status, 401, "{applet} refused the gateway:\n{response}");
    }
}
