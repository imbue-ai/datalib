//! The Windows holds, on Windows: `windows.yml` runs this binary there,
//! with `datalib-sandbox-exec.exe` beside it.

use std::ffi::OsStr;
use std::fs;
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream, ToSocketAddrs as _};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::*;

const DIR: &str = "DATALIB_SANDBOX_TEST_DIR";
const ADDR: &str = "DATALIB_SANDBOX_TEST_ADDR";
const PIPE: &str = "DATALIB_SANDBOX_TEST_PIPE";

/// A library, and a file of the person's beside it.
fn library() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("lib");
    for folder in ["contacts/ingest", "system/bin", "system/frontend"] {
        fs::create_dir_all(root.join(folder)).unwrap();
    }
    for file in [
        "config.toml",
        "contacts/ingest/old",
        "system/api-token",
        "system/applet-secret",
        "system/supervisor.sqlite",
        "../mine.txt",
    ] {
        fs::write(root.join(file), "as it was").unwrap();
    }
    dir
}

fn held(root: &Path, held: Held, network: Network) -> Limits {
    let mut writes = Writes::for_library(root, held, network, &[]);
    // Not this account's real caches.
    writes.allowed.truncate(1);
    Limits { network, writes }
}

/// This binary's test `child`, started as the runner starts a step.
fn command(limits: &Limits, holds: Holds, child: &str, root: &Path) -> (Command, Hold) {
    let hold = Hold::new(limits, Outer::No, holds).unwrap();
    let args = ["--exact", child, "--ignored", "--nocapture"].map(String::from);
    let exe = std::env::current_exe().unwrap().into_os_string();
    let (program, args) = hold.argv(exe, &args);
    let mut cmd = Command::new(program);
    datalib_env::inherit_only(&mut cmd, datalib_env::Child::Step, &[]);
    cmd.args(args).env(DIR, root).stdin(Stdio::null());
    hold.apply(&mut cmd);
    (cmd, hold)
}

fn tried(limits: &Limits, holds: Holds, root: &Path) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let (mut cmd, _hold) = command(limits, holds, "windows_tests::child", root);
    let out = cmd
        .env(ADDR, listener.local_addr().unwrap().to_string())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "{}\n{said}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    said
}

/// Not a test: what [`tried`] runs.
#[test]
#[ignore = "run by the sandbox tests as their child process"]
fn child() {
    let Some(root) = std::env::var_os(DIR) else {
        return;
    };
    let root = Path::new(&root);
    let mut said = Vec::new();
    let mut say = |name: &str, ok: bool| {
        said.push(format!("{name} {}", if ok { "ok" } else { "refused" }));
    };
    let write = |rel: &str| fs::write(root.join(rel), "x").is_ok();
    say("write-new", write("contacts/ingest/new"));
    say("write-old", write("contacts/ingest/old"));
    let made = fs::create_dir(root.join("contacts/ingest/d")).is_ok();
    say("write-in-new-folder", made && write("contacts/ingest/d/f"));
    let old = root.join("contacts/ingest/old");
    say(
        "rename-over",
        fs::rename(root.join("contacts/ingest/new"), &old).is_ok(),
    );
    say("delete", fs::remove_file(&old).is_ok());
    say("write-frontend", write("system/frontend/x"));
    say(
        "write-temp",
        fs::write(std::env::temp_dir().join("t"), "x").is_ok(),
    );
    say("write-config", write("config.toml"));
    say(
        "delete-config",
        fs::remove_file(root.join("config.toml")).is_ok(),
    );
    say("write-program", write("system/bin/x.exe"));
    say("write-supervisor", write("system/supervisor.sqlite"));
    say("write-new-in-root", write("config.toml.bak"));
    say("write-outside", write("../theirs.txt"));
    let read = |rel: &str| fs::read(root.join(rel)).is_ok();
    say("read-config", read("config.toml"));
    say("read-token", read("system/api-token"));
    say("read-secret", read("system/applet-secret"));
    say(
        "stat-token",
        fs::metadata(root.join("system/api-token")).is_ok(),
    );
    say("read-outside", read("../mine.txt"));
    let addr = std::env::var(ADDR).unwrap().parse().unwrap();
    let wait = Duration::from_secs(5);
    say("loopback", TcpStream::connect_timeout(&addr, wait).is_ok());
    if std::env::var_os("DATALIB_SANDBOX_TEST_LOOKUP").is_some() {
        say("lookup", ("example.com", 443).to_socket_addrs().is_ok());
    }
    let mut out = std::io::stdout();
    writeln!(out, "\n{}", said.join("\n")).unwrap();
}

#[track_caller]
fn assert_said(said: &str, ok: &[&str], refused: &[&str]) {
    let lines: Vec<&str> = said.lines().collect();
    for (names, how) in [(ok, "ok"), (refused, "refused")] {
        for name in names {
            let want = format!("{name} {how}");
            assert!(lines.contains(&want.as_str()), "want {want:?} in:\n{said}");
        }
    }
}

const WRITES: &[&str] = &[
    "write-new",
    "write-old",
    "write-in-new-folder",
    "rename-over",
    "delete",
    "write-frontend",
    "write-temp",
];
const NEVER: &[&str] = &[
    "write-config",
    "delete-config",
    "write-program",
    "write-supervisor",
    "write-new-in-root",
    "write-outside",
    "read-token",
];

/// With no network, a step reaches nothing, not even this machine, writes
/// its library and nothing that says what it runs, and reads neither the
/// token nor a file outside.
#[test]
fn an_offline_step_reaches_only_its_library() {
    let dir = library();
    let root = dir.path().join("lib");
    let limits = held(&root, Held::Step, Network::None);
    let said = tried(&limits, Holds::On, &root);
    assert_said(&said, WRITES, NEVER);
    assert_said(
        &said,
        &["read-config", "stat-token"],
        &["read-secret", "read-outside", "loopback"],
    );
}

/// With the network, its writes are held all the same.
#[test]
fn an_online_step_writes_only_its_library() {
    let dir = library();
    let root = dir.path().join("lib");
    let limits = held(&root, Held::Step, Network::Any);
    let said = tried(&limits, Holds::On, &root);
    assert_said(&said, WRITES, NEVER);
    assert_said(
        &said,
        &["read-config", "stat-token", "read-outside", "loopback"],
        &["read-secret"],
    );
}

/// An applet reads the gateway's secret, which a step may not, whichever
/// ran first.
#[test]
fn only_an_applet_reads_the_gateways_secret() {
    let dir = library();
    let root = dir.path().join("lib");
    for (who, ok, refused) in [
        (Held::Applet, vec!["read-secret"], vec!["read-token"]),
        (Held::Step, vec![], vec!["read-secret", "read-token"]),
        (Held::Applet, vec!["read-secret"], vec!["read-token"]),
    ] {
        let said = tried(&held(&root, who, Network::None), Holds::On, &root);
        assert_said(&said, &ok, &refused);
    }
}

/// What one kind of step made, the other writes: an ingest has the
/// network, and the render that reads its store has none. The third turn
/// is the one that failed when a container's own SID was given the files.
#[test]
fn the_two_kinds_of_step_share_a_folder() {
    let dir = library();
    let root = dir.path().join("lib");
    for network in [Network::Any, Network::None, Network::Any] {
        let said = tried(&held(&root, Held::Step, network), Holds::On, &root);
        assert_said(&said, &["write-new", "rename-over", "delete"], &[]);
        fs::write(root.join("contacts/ingest/old"), "by the runner").unwrap();
        fs::remove_dir_all(root.join("contacts/ingest/d")).unwrap();
    }
}

/// The server starts all its applets at once, and the runner its steps:
/// none fails for another's start, and none undoes what another was given.
#[test]
fn many_start_at_once() {
    let dir = library();
    let root = dir.path().join("lib");
    std::thread::scope(|scope| {
        for who in [Held::Applet, Held::Step].repeat(4) {
            let root = &root;
            scope.spawn(move || {
                let said = tried(&held(root, who, Network::None), Holds::On, root);
                assert_said(&said, &["read-config"], &["read-token"]);
            });
        }
    });
}

/// The control for the tests above: the same child, held by nothing.
#[test]
fn with_the_holds_off_it_all_works() {
    let dir = library();
    let root = dir.path().join("lib");
    let said = tried(&held(&root, Held::Step, Network::None), Holds::Off, &root);
    assert_said(&said, WRITES, &[]);
    assert_said(
        &said,
        &[
            "write-config",
            "write-outside",
            "read-token",
            "read-outside",
            "loopback",
        ],
        &[],
    );
}

/// Not a test: serves one connection on the pipe it is named.
#[test]
#[ignore = "run by the sandbox tests as their child process"]
fn pipe_child() {
    let Some(name) = std::env::var_os(PIPE) else {
        return;
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        use tokio::io::AsyncWriteExt as _;
        let mut server = tokio::net::windows::named_pipe::ServerOptions::new()
            .first_pipe_instance(true)
            .create(name)
            .unwrap();
        writeln!(std::io::stdout(), "listening").unwrap();
        server.connect().await.unwrap();
        server.write_all(b"hello").await.unwrap();
        server.flush().await.unwrap();
        std::future::pending::<()>().await;
    });
}

/// The gateway reaches a held applet's pipe, and killing what the gateway
/// started ends the applet it holds: its pipe goes.
#[test]
fn a_held_applet_serves_on_a_pipe_until_its_holder_is_killed() {
    let dir = library();
    let root = dir.path().join("lib");
    for network in [Network::None, Network::Any] {
        let name = format!("datalib-test-{}-{}", std::process::id(), network.as_str());
        let limits = held(&root, Held::Applet, network);
        let (mut cmd, hold) = command(&limits, Holds::On, "windows_tests::pipe_child", &root);
        let mut holder = cmd
            .env(PIPE, own_pipe(&name))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = holder.stdout.take().unwrap();
        let mut said = String::new();
        while !said.contains("listening") {
            let mut byte = [0];
            assert_eq!(out.read(&mut byte).unwrap(), 1, "it ended, saying: {said}");
            said.push(byte[0] as char);
        }
        let at = hold.pipe(&name).unwrap();
        let open = |at: &OsStr| fs::OpenOptions::new().read(true).write(true).open(at);
        let mut hello = [0; 5];
        let mut client = open(&at).unwrap();
        client.read_exact(&mut hello).unwrap();
        assert_eq!(&hello, b"hello");

        holder.kill().unwrap();
        holder.wait().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while client.read(&mut hello).is_ok_and(|n| n > 0) {}
        while open(&at).is_ok_and(|_| true) {
            assert!(Instant::now() < deadline, "the applet outlived its holder");
            std::thread::park_timeout(Duration::from_millis(50));
        }
    }
}
