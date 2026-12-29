//! The `unified_grid_and_search_index` applet as the gateway runs it: the real binary, on
//! a unix socket, with the data root and the secret's file in its
//! environment and the parent pipe on stdin.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, OnceLock};
use std::time::{Duration, Instant};

/// A group's node, by the name the tree calls it.
fn group(id: &str) -> String {
    datalib_uri::library::group_name(id)
}

/// A step's node, by the name the tree calls it.
fn step(id: &str) -> String {
    datalib_uri::library::step_name(id)
}

const SECRET: &str = "a-test-secret";
const DEADLINE: Duration = Duration::from_secs(30);

fn applet_bin() -> Command {
    // Absolute, because the gateway starts the applet in the data root.
    let bin = std::env::var("APPLET_BIN").expect("APPLET_BIN from the BUILD rule");
    let mut cmd = Command::new(std::fs::canonicalize(bin).expect("the applet binary"));
    cmd.env_remove(super::DATA_ROOT_ENV).env(
        datalib_runtime::models::MODELS_DIR_ENV,
        datalib_search_fixture::models_dir(),
    );
    cmd
}

fn secret_file() -> &'static Path {
    static FILE: OnceLock<tempfile::TempPath> = OnceLock::new();
    FILE.get_or_init(|| {
        let file = tempfile::NamedTempFile::new()
            .expect("temp file")
            .into_temp_path();
        datalib_env::secret_file::write(&file, SECRET).expect("write the secret");
        file
    })
}

/// Where one applet listens, in a directory of its own under `/tmp`, as
/// the gateway places it: a socket's path is limited to about 100 bytes.
struct Socket {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl Socket {
    fn new() -> Socket {
        let dir = tempfile::Builder::new()
            .prefix("datalib-")
            .tempdir_in("/tmp")
            .expect("a socket directory");
        let path = dir.path().join("s");
        Socket { _dir: dir, path }
    }
}

fn applet(socket: &Socket) -> Command {
    let mut cmd = applet_bin();
    cmd.arg("unified_grid_and_search_index")
        .arg("--socket")
        .arg(&socket.path)
        .env(crate::gate::ENV_SECRET_FILE, secret_file());
    cmd
}

fn search_command(root: &std::path::Path, q: &str) -> Command {
    let mut cmd = applet_bin();
    cmd.arg("search").arg(root).arg(q);
    cmd
}

/// Returns once the applet prints `DATALIB_APPLET_READY` on stdout.
fn wait_until_ready(child: &mut Child) {
    let stdout = child.stdout.take().expect("piped stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if line == "DATALIB_APPLET_READY" {
                let _ = tx.send(());
            }
        }
    });
    rx.recv_timeout(DEADLINE)
        .expect("the applet never said it was ready")
}

fn get(socket: &Socket, path: &str, secret: Option<&str>) -> (u16, serde_json::Value) {
    let secret = secret
        .map(|s| format!("{}: {s}\r\n", crate::gate::SECRET_HEADER))
        .unwrap_or_default();
    let (head, body) = exchange(
        socket,
        &format!("GET {path} HTTP/1.1\r\nHost: applet\r\n{secret}Connection: close\r\n\r\n"),
    );
    (status_of(&head), body)
}

fn post(socket: &Socket, path: &str, body: &str) -> (u16, serde_json::Value) {
    let (head, body) = post_for_head(socket, path, body);
    (status_of(&head), body)
}

fn post_for_head(socket: &Socket, path: &str, body: &str) -> (String, serde_json::Value) {
    exchange(
        socket,
        &format!(
            "POST {path} HTTP/1.1\r\nHost: applet\r\n{}: {SECRET}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            crate::gate::SECRET_HEADER,
            body.len()
        ),
    )
}

fn exchange(socket: &Socket, request: &str) -> (String, serde_json::Value) {
    let mut conn = UnixStream::connect(&socket.path).expect("connect");
    conn.write_all(request.as_bytes()).expect("send");
    let mut response = String::new();
    conn.read_to_string(&mut response).expect("read");
    let (head, body) = response.split_once("\r\n\r\n").expect("a head and a body");
    (
        head.to_string(),
        serde_json::from_str(body).expect("a JSON body"),
    )
}

fn get_bytes(socket: &Socket, path: &str) -> (String, Vec<u8>) {
    let mut conn = UnixStream::connect(&socket.path).expect("connect");
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: applet\r\n{}: {SECRET}\r\nConnection: close\r\n\r\n",
        crate::gate::SECRET_HEADER
    );
    conn.write_all(request.as_bytes()).expect("send");
    let mut response = Vec::new();
    conn.read_to_end(&mut response).expect("read");
    let split = response
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("a head and a body");
    (
        String::from_utf8(response[..split].to_vec()).expect("a text head"),
        response[split + 4..].to_vec(),
    )
}

fn status_of(head: &str) -> u16 {
    head[9..12].parse().expect("a status code")
}

/// What the applet says it read, in the header the gateway logs.
fn rows_read(head: &str) -> u64 {
    head.lines()
        .find_map(|l| l.strip_prefix(datalib_sql_work::ROWS_READ_HEADER))
        .and_then(|v| v.trim_start_matches(':').trim().parse().ok())
        .unwrap_or_else(|| panic!("no count of the rows read in:\n{head}"))
}

fn exit_code_within_deadline(child: &mut Child) -> Option<i32> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().expect("wait") {
            return status.code();
        }
        assert!(start.elapsed() < DEADLINE, "the applet did not exit");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Started the way the gateway starts it, the applet says it is ready, answers a search that carries the secret, refuses one that does
/// not, and exits cleanly when its parent's pipe closes.
#[test]
fn it_serves_the_root_it_was_started_on_and_leaves_with_its_parent() {
    let root = tempfile::tempdir().unwrap();
    datalib_search_fixture::copy_grid_index(root.path());
    let socket = Socket::new();
    let mut child = applet(&socket)
        .env(super::DATA_ROOT_ENV, root.path())
        .env("DATALIB_PARENT_PIPE", "0")
        .current_dir(root.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the applet");
    wait_until_ready(&mut child);

    let (status, body) = get(&socket, "/search?q=&limit=3", Some(SECRET));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["rows"].as_array().map(Vec::len), Some(3), "{body}");
    assert!(body["total"].as_u64() > Some(3), "{body}");

    let (status, _) = get(&socket, "/search?q=", None);
    assert_eq!(status, 401, "a request without the secret got through");

    drop(child.stdin.take());
    assert_eq!(exit_code_within_deadline(&mut child), Some(0));
}

/// An applet that has loaded the search model still exits cleanly when its
/// parent goes, as when the app quits. On a mac, ggml's Metal teardown
/// aborted the process while the model was loaded, leaving a crash report.
#[test]
fn it_leaves_with_its_parent_after_a_search_by_meaning() {
    let root = tempfile::tempdir().unwrap();
    datalib_search_fixture::materialize_root(root.path());
    let log = root.path().join("applet.stderr");
    let socket = Socket::new();
    let mut child = applet(&socket)
        .env(super::DATA_ROOT_ENV, root.path())
        .env("DATALIB_PARENT_PIPE", "0")
        .env("RUST_LOG", "info")
        .current_dir(root.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .expect("start the applet");
    wait_until_ready(&mut child);

    let (status, body) = get(&socket, "/search?q=the%20enterprise&limit=3", Some(SECRET));
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["query_echo"]["search_error"],
        serde_json::Value::Null,
        "{body}"
    );
    let stderr = std::fs::read_to_string(&log).unwrap();
    assert!(
        stderr.contains("loaded the search model"),
        "the search never loaded the model, so this exit tests nothing:\n{stderr}"
    );

    drop(child.stdin.take());
    let code = exit_code_within_deadline(&mut child);
    let stderr = std::fs::read_to_string(&log).unwrap();
    assert_eq!(code, Some(0), "{stderr}");
}

/// With no data root the applet says which variable it wanted and stops,
/// rather than serving whatever directory it happened to start in.
#[test]
fn without_a_data_root_it_says_so_and_stops() {
    let out = applet(&Socket::new()).output().expect("run the applet");
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(super::DATA_ROOT_ENV), "{stderr}");
}

/// Who a handle is, from the index alone: every source that mentioned
/// Picard's address gives one account of him, and a handle no source
/// mentions is absent rather than an error.
#[test]
fn people_by_handle_gives_each_sources_account() {
    let root = tempfile::tempdir().unwrap();
    datalib_search_fixture::copy_grid_index(root.path());
    let socket = Socket::new();
    let mut child = applet(&socket)
        .env(super::DATA_ROOT_ENV, root.path())
        .current_dir(root.path())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the applet");
    wait_until_ready(&mut child);

    let picard = "email:picard@enterprise.starfleet";
    let (status, body) = post(
        &socket,
        "/people",
        &format!(r#"{{"handles":["{picard}","email:nobody@nowhere.test"]}}"#),
    );
    assert_eq!(status, 200, "{body}");
    let people = body["people"].as_object().expect("a map by handle");
    assert_eq!(people.len(), 1, "{body}");
    let mut sources: Vec<&str> = people[picard]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["source_id"].as_str().unwrap())
        .collect();
    sources.sort();
    assert_eq!(
        sources,
        [
            "discord",
            "facebook",
            "google-calendar",
            "google-chat",
            "google-drive",
            "google-takeout",
            "granola",
            "slack",
            "tng_contacts",
            "tng_email"
        ],
        "{body}"
    );
    // Granola names its account by address alone, so it calls him "Me";
    // a calendar knows its owner only by address, so it gives no name.
    for c in people[picard].as_array().unwrap() {
        let named = match c["source_id"].as_str() {
            Some("granola") => serde_json::json!("Me"),
            Some("google-calendar") => serde_json::Value::Null,
            _ => serde_json::json!("Jean-Luc Picard"),
        };
        assert_eq!(c["names"][0], named, "{body}");
    }
    child.kill().ok();
}

/// The contacts list's counts and its *Not in contacts* tab: a contact's
/// count is what `from:contact:` finds, and the tab is everyone on no
/// contact, not the library's owner or `me`, whoever wrote the most first
/// and who wrote nothing last, with a sender marked not real only when
/// asked for, and marked.
#[test]
fn contacts_are_counted_as_from_finds_and_unfiled_is_everyone_else() {
    let root = tempfile::tempdir().unwrap();
    datalib_search_fixture::copy_grid_index(root.path());
    let riker_handles = [
        "email:riker@enterprise.starfleet",
        "slack:T_NCC1701D/U_RIKER",
    ];
    let quark = "email:prizes@quarks.example";
    let riker = tokio::runtime::Runtime::new().unwrap().block_on(async {
        let path = datalib_contacts::store_path(root.path());
        let store = datalib_contacts::Store::open(&path).await.unwrap();
        let handles: Vec<datalib_handle::Handle> = riker_handles
            .iter()
            .map(|h| datalib_handle::Handle::parse(h).unwrap())
            .collect();
        let riker = store.create("Will Riker", &handles).await.unwrap();
        store.close().await;
        let annotations = datalib_annotations::Store::open(root.path()).await.unwrap();
        let real = datalib_annotations::LabelRef {
            role: Some(datalib_annotations::Role::Real),
            ..Default::default()
        };
        annotations
            .file(&[quark.to_string()], &real, Some(false), &[])
            .await
            .unwrap()
            .unwrap();
        annotations.close().await;
        riker
    });
    let socket = Socket::new();
    let mut child = applet(&socket)
        .env(super::DATA_ROOT_ENV, root.path())
        .current_dir(root.path())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the applet");
    wait_until_ready(&mut child);

    let (status, body) = get(&socket, "/people/contacts", Some(SECRET));
    assert_eq!(status, 200, "{body}");
    let items = body["counts"][&riker]["items"].as_u64().expect("a count");
    let found = search_command(root.path(), &format!("from:contact:{riker}"))
        .args(["--limit", "100000"])
        .output()
        .expect("run the search command");
    let found: serde_json::Value = serde_json::from_slice(&found.stdout).expect("JSON");
    let found = found["rows"].as_array().map_or(0, Vec::len) as u64;
    assert!(
        found > 0,
        "Riker wrote nothing here, so this checks nothing"
    );
    assert_eq!(items, found, "the count is what from: finds");

    let handles = |body: &serde_json::Value| -> Vec<String> {
        body["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["handle"].as_str().unwrap().to_string())
            .collect()
    };
    let (status, body) = get(&socket, "/people/unfiled", Some(SECRET));
    assert_eq!(status, 200, "{body}");
    let unfiled = handles(&body);
    assert!(!unfiled.is_empty(), "{body}");
    for gone in riker_handles
        .iter()
        .chain(&["email:picard@enterprise.starfleet", "me:self", quark])
    {
        assert!(!unfiled.iter().any(|h| h == gone), "{gone} in {unfiled:?}");
    }
    let counts: Vec<u64> = body["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["items"].as_u64().unwrap())
        .collect();
    assert!(counts.windows(2).all(|w| w[0] >= w[1]), "{counts:?}");
    assert_eq!(
        counts.last(),
        Some(&0),
        "who a source only names is listed too: {counts:?}"
    );

    let (_, body) = get(&socket, "/people/unfiled?not_real=true", Some(SECRET));
    let quarks = body["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["handle"] == quark)
        .expect("a sender marked not real, when asked for");
    assert_eq!(quarks["marks"][0]["text"], "not real", "{quarks}");
    child.kill().ok();
}

/// `/sql` as the gateway reaches it: the store listing names the grid
/// index, a query over it answers a page, and neither route answers
/// without the secret.
#[test]
fn sql_reads_a_store_it_lists() {
    let root = tempfile::tempdir().unwrap();
    datalib_search_fixture::copy_grid_index(root.path());
    let socket = Socket::new();
    let mut child = applet(&socket)
        .env(super::DATA_ROOT_ENV, root.path())
        .current_dir(root.path())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the applet");
    wait_until_ready(&mut child);
    let grid = "unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite";

    let (status, body) = get(&socket, "/sql/stores", Some(SECRET));
    assert_eq!(status, 200, "{body}");
    let listed: Vec<&str> = body["stores"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["store"].as_str().unwrap())
        .collect();
    assert!(listed.contains(&grid), "{body}");

    let (status, body) = post(
        &socket,
        "/sql",
        &serde_json::json!({
            "store": grid,
            "sql": "SELECT source_id, count(*) AS n FROM datalib_nodes WHERE source_id = :source GROUP BY 1",
            "params": {"source": "slack"},
        })
        .to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["columns"],
        serde_json::json!(["source_id", "n"]),
        "{body}"
    );
    assert_eq!(body["rows"][0][0], "slack", "{body}");
    assert!(body["rows"][0][1].as_i64() > Some(0), "{body}");
    assert_eq!(body["next_offset"], serde_json::Value::Null, "{body}");

    let (status, _) = get(&socket, "/sql/stores", None);
    assert_eq!(status, 401, "a request without the secret got through");
    child.kill().ok();
}

/// An answer says how many rows were read for it, whichever thread read
/// them: `/sql` reads on a blocking thread through SQLite's own API, and
/// `/people` on the connection's through sqlx.
#[test]
fn an_answer_says_how_many_rows_it_took() {
    let root = tempfile::tempdir().unwrap();
    datalib_search_fixture::copy_grid_index(root.path());
    let socket = Socket::new();
    let mut child = applet(&socket)
        .env(super::DATA_ROOT_ENV, root.path())
        .current_dir(root.path())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the applet");
    wait_until_ready(&mut child);

    let read_for = |limit: usize| {
        let asked = serde_json::json!({
            "store": "unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite",
            "sql": format!("SELECT uuid FROM datalib_nodes LIMIT {limit}"),
        });
        let (head, body) = post_for_head(&socket, "/sql", &asked.to_string());
        assert_eq!(body["rows"].as_array().map(Vec::len), Some(limit), "{body}");
        rows_read(&head)
    };
    assert_eq!(read_for(50) - read_for(10), 40);

    let picard = "email:picard@enterprise.starfleet";
    let asked = serde_json::json!({ "handles": [picard] });
    let (head, body) = post_for_head(&socket, "/people", &asked.to_string());
    let answered = body["people"][picard].as_array().expect("people").len() as u64;
    assert!(answered > 0, "{body}");
    assert!(rows_read(&head) >= answered, "{head}");
    child.kill().ok();
}

/// Golden of the Lightroom fixture's Library tree, every level opened, as
/// `datalib-applet tree` prints it: the source's steps, then its catalog
/// and the sections, folders, collections, people and keywords in it,
/// each photo under every place it is filed. The TNG library's tree is
/// golden in `curated_overlay`'s TNG test, with its labels.
#[test]
fn the_lightroom_library_tree_is_as_recorded() {
    let root = tempfile::tempdir().unwrap();
    datalib_search_fixture::materialize_index_root("LIGHTROOM_INDEX_RLOC", root.path());
    std::fs::write(
        root.path().join("config.toml"),
        r#"
[[groups]]
id = "tng_lightroom"
type = "lightroom"

[[steps]]
id = "tng_lightroom/ingest"
command = "datalib-step run ingest lightroom"

[[steps]]
id = "tng_lightroom/render_markdown"
command = "datalib-step run render_markdown lightroom"
"#,
    )
    .unwrap();
    let out = applet_bin()
        .arg("tree")
        .arg(root.path())
        .output()
        .expect("run datalib-applet tree");
    assert!(
        out.status.success(),
        "datalib-applet tree failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let tree = String::from_utf8(out.stdout).expect("the tree is UTF-8");
    assert!(!tree.contains("(no row)"), "an item with no row:\n{tree}");
    insta::assert_snapshot!("lightroom_library_tree", tree);
}

/// The Library tree read through its routes, every kind of node asked for
/// and answered by its `datalib:` name: the top is the areas; Sources
/// holds each source's data in the config's order, opening on its
/// places; Manage › Sources holds the sources' groups, each opening on
/// its steps; Applets holds Contacts, which holds the labels the contacts
/// applet places; Manage holds the comparisons, the indexes and every
/// applet. A route-only spelling an agent may still send is refused.
#[test]
fn the_library_tree_is_read_by_name_for_every_kind_of_node() {
    use datalib_uri::library::Area;
    let root = tempfile::tempdir().unwrap();
    datalib_search_fixture::copy_grid_index(root.path());
    std::fs::write(
        root.path().join("config.toml"),
        r#"
[[groups]]
id = "tng_email"
name = "Starfleet mail"
type = "email"

[[groups]]
id = "unified_grid_and_search_index"

[[groups]]
id = "slack"
type = "slack"

[[groups]]
id = "slack-diff"
type = "diff"

[[groups]]
id = "applets_only"

[[steps]]
id = "slack/ingest"
command = "datalib-step run ingest slack"

[[steps]]
id = "tng_email/ingest"
command = "datalib-step run ingest email"

[[steps]]
id = "tng_email/render_markdown"
command = "datalib-step run render_markdown email"
inputs = ["tng_email/ingest"]

[[steps]]
id = "unified_grid_and_search_index"
command = "datalib-step run unified_grid_and_search_index"
config_entries = true

[[steps]]
id = "slack-diff/render_markdown"
command = "datalib-step run render_markdown diff"

[[applets]]
group = "unified_grid_and_search_index"
id = "unified_grid_and_search_index"
command = "datalib-applet unified_grid_and_search_index"

[[applets]]
group = "applets_only"
id = "datalib_contacts"
command = "datalib-applet datalib_contacts"

[[applets]]
group = "applets_only"
id = "datalib_annotations"
command = "datalib-applet datalib_annotations"
"#,
    )
    .unwrap();
    let socket = Socket::new();
    let mut child = applet(&socket)
        .env(super::DATA_ROOT_ENV, root.path())
        .current_dir(root.path())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the applet");
    wait_until_ready(&mut child);
    let children = |node: &str| -> Vec<serde_json::Value> {
        let path = if node.is_empty() {
            "/library/children".to_string()
        } else {
            format!("/library/children?node={node}")
        };
        let (status, body) = get(&socket, &path, Some(SECRET));
        assert_eq!(status, 200, "{node}: {body}");
        body["children"].as_array().unwrap().clone()
    };
    let names = |level: &[serde_json::Value]| -> Vec<String> {
        level
            .iter()
            .map(|c| c["name"].as_str().unwrap().to_string())
            .collect()
    };
    let area = |a: Area| a.name().write();

    let top = children("");
    assert_eq!(
        names(&top),
        [
            area(Area::Data),
            "datalib:applet/datalib_contacts".to_string(),
            "datalib:applet/datalib_annotations".to_string(),
            area(Area::Manage)
        ]
    );
    assert!(
        top.iter().all(|c| c.get("id").is_none()),
        "a child is its name"
    );
    let data = |id: &str| {
        format!(
            "datalib:node/{}",
            datalib_uri::library::source_data_uuid(id)
        )
    };
    let sources = children(&area(Area::Data));
    assert_eq!(names(&sources), [data("tng_email"), data("slack")]);
    assert_eq!(sources[0]["label"], "Starfleet mail");
    assert_eq!(sources[0]["mark"], "email");
    assert_eq!(sources[0]["source"], "tng_email");
    assert_eq!(sources[0]["has_children"], true);

    assert_eq!(children(&area(Area::Manage)).len(), 7);
    let groups = children(&area(Area::SourcesTable));
    assert_eq!(names(&groups), [group("tng_email"), group("slack")]);
    assert!(groups.iter().all(|g| g["has_children"] == true));
    assert!(groups.iter().all(|g| g.get("source").is_none()));
    assert_eq!(
        names(&children(&area(Area::Comparisons))),
        [group("slack-diff")]
    );
    assert_eq!(
        names(&children(&area(Area::Indexes))),
        [group("unified_grid_and_search_index")],
        "a group that only files applets is no index"
    );
    assert_eq!(
        names(&children(&group("unified_grid_and_search_index"))),
        [step("unified_grid_and_search_index")]
    );
    assert_eq!(
        names(&children(&area(Area::AllApplets))),
        [
            "datalib:applet/unified_grid_and_search_index",
            "datalib:applet/datalib_contacts",
            "datalib:applet/datalib_annotations"
        ]
    );
    assert!(children(&area(Area::Settings)).is_empty());
    assert!(children(&area(Area::Config)).is_empty());

    assert!(
        children(&area(Area::Applets)).is_empty(),
        "no longer a level of the tree"
    );
    assert_eq!(top[1]["label"], "Contacts");
    assert_eq!(
        top[1]["has_children"], false,
        "labels are not the contacts app's"
    );
    assert_eq!(top[2]["has_children"], false, "no Annotations store yet");
    let (away_uuid, clients_uuid) = tokio::runtime::Runtime::new().unwrap().block_on(async {
        let store = datalib_contacts::Store::open(&datalib_contacts::store_path(root.path()))
            .await
            .unwrap();
        let riker = store.create("Will Riker", &[]).await.unwrap();
        store.close().await;
        let annotations = datalib_annotations::Store::open(root.path()).await.unwrap();
        let away = annotations
            .make_label("Away team", None)
            .await
            .unwrap()
            .unwrap();
        let clients = annotations
            .make_label("Clients", Some(&away))
            .await
            .unwrap()
            .unwrap();
        let by = datalib_annotations::LabelRef {
            label_uuid: Some(away.clone()),
            ..Default::default()
        };
        annotations
            .file(&[format!("datalib:contact/{riker}")], &by, Some(true), &[])
            .await
            .unwrap()
            .unwrap();
        annotations.close().await;
        (away, clients)
    });
    assert_eq!(children("")[2]["has_children"], true);
    let labels = children("datalib:applet/datalib_annotations");
    let away = format!("datalib:node/{away_uuid}");
    let clients = format!("datalib:node/{clients_uuid}");
    let shown: Vec<&str> = labels
        .iter()
        .map(|l| l["label"].as_str().unwrap())
        .collect();
    assert_eq!(shown, ["Away team", "Bookmarks", "Muted problems", "Real"]);
    assert_eq!(labels[0]["name"], away.as_str());
    assert_eq!(labels[0]["description"], "1");
    assert_eq!(labels[0]["annotation_label"], true);
    assert_eq!(labels[0]["has_children"], true);
    assert_eq!(names(&children(&away)), [clients.as_str()]);

    // A source's group holds its steps and nothing else.
    assert_eq!(
        names(&children(&group("tng_email"))),
        [step("tng_email/ingest"), step("tng_email/render_markdown")]
    );
    assert!(children(&step("tng_email/ingest")).is_empty());

    // A source's data holds its account, and the account its labels.
    let account = children(&data("tng_email"));
    assert_eq!(account.len(), 1);
    assert_eq!(account[0]["kind"], "Email Account");
    let account_name = account[0]["name"].as_str().unwrap();
    let mailboxes = children(account_name);
    assert!(mailboxes.iter().any(|m| m["label"] == "Inbox"));
    assert!(
        mailboxes.iter().all(|m| m["kind"] == "Email Label"),
        "no thread or message is a place"
    );

    // Where each lives, by name.
    let path = |node: &str| -> Vec<String> {
        let (status, body) = get(&socket, &format!("/library/path?node={node}"), Some(SECRET));
        assert_eq!(status, 200, "{node}: {body}");
        serde_json::from_value(body["path"].clone()).unwrap()
    };
    assert_eq!(
        path(&clients),
        [
            "datalib:applet/datalib_annotations".to_string(),
            away.clone(),
            clients.clone()
        ]
    );
    assert_eq!(
        path(&group("tng_email")),
        [
            area(Area::Manage),
            area(Area::SourcesTable),
            group("tng_email")
        ]
    );
    assert_eq!(
        path(&step("tng_email/ingest")),
        [
            area(Area::Manage),
            area(Area::SourcesTable),
            group("tng_email"),
            step("tng_email/ingest")
        ]
    );
    assert_eq!(
        path(account_name),
        [
            area(Area::Data),
            data("tng_email"),
            account_name.to_string()
        ]
    );
    let (status, body) = get(
        &socket,
        &format!("/library/node?node={}", data("tng_email")),
        Some(SECRET),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["node"]["label"], "Starfleet mail");
    assert_eq!(body["node"]["source"], "tng_email");
    assert_eq!(body["node"]["has_children"], true);
    assert_eq!(
        path(&group("slack-diff")),
        [
            area(Area::Manage),
            area(Area::Comparisons),
            group("slack-diff")
        ]
    );
    assert_eq!(
        path("datalib:applet/unified_grid_and_search_index"),
        [
            area(Area::Manage),
            area(Area::AllApplets),
            "datalib:applet/unified_grid_and_search_index".to_string()
        ]
    );
    let (status, body) = get(&socket, &format!("/library/node?node={away}"), Some(SECRET));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["node"]["label"], "Away team");

    // What an agent still sending a route-only spelling gets: a 400 that
    // says how to name a node.
    for old in [
        "sources:",
        "source:slack",
        "contacts:label:Away%20team",
        "../config.toml",
    ] {
        let (status, body) = get(
            &socket,
            &format!("/library/children?node={old}"),
            Some(SECRET),
        );
        assert_eq!(status, 400, "{old}: {body}");
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("datalib:node/<uuid>"),
            "{body}"
        );
    }
    child.kill().ok();
}

/// A contact is a node whose parent is the contacts app: `/library/node`
/// names it, `/library/path` answers that place and the contact to show
/// there, and a contact merged away answers as the one it was merged into.
/// A handle lives nowhere, so neither route takes one.
#[test]
fn a_contact_lives_in_the_contacts_app_and_a_handle_nowhere() {
    let root = tempfile::tempdir().unwrap();
    datalib_search_fixture::copy_grid_index(root.path());
    std::fs::write(
        root.path().join("config.toml"),
        r#"
[[applets]]
group = "applets_only"
id = "datalib_contacts"
command = "datalib-applet datalib_contacts"
"#,
    )
    .unwrap();
    let (riker, old) = tokio::runtime::Runtime::new().unwrap().block_on(async {
        let store = datalib_contacts::Store::open(&datalib_contacts::store_path(root.path()))
            .await
            .unwrap();
        let riker = store.create("Will Riker", &[]).await.unwrap();
        let old = store.create("W. Riker", &[]).await.unwrap();
        store.merge(&old, &riker).await.unwrap();
        store.close().await;
        (riker, old)
    });
    let socket = Socket::new();
    let mut child = applet(&socket)
        .env(super::DATA_ROOT_ENV, root.path())
        .current_dir(root.path())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the applet");
    wait_until_ready(&mut child);
    let contact = |id: &str| format!("datalib:contact/{id}");
    let ask = |route: &str, node: &str| {
        get(
            &socket,
            &format!("/library/{route}?node={node}"),
            Some(SECRET),
        )
    };

    let (status, body) = ask("node", &contact(&riker));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["node"]["label"], "Will Riker");
    assert_eq!(body["node"]["kind"], "Contact");
    assert_eq!(body["node"]["has_children"], false);
    let (status, body) = ask("node", &contact(&old));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["node"]["name"], contact(&riker), "merged into Riker");

    let (status, body) = ask("path", &contact(&old));
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["path"],
        serde_json::json!(["datalib:applet/datalib_contacts"])
    );
    assert_eq!(body["open"], contact(&riker));
    let (status, body) = ask("children", &contact(&riker));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["children"], serde_json::json!([]));
    let (status, body) = ask("path", &contact(UNKNOWN));
    assert_eq!(status, 404, "{body}");

    let mailto = "mailto:riker@enterprise.org";
    for route in ["node", "path", "children"] {
        let (status, body) = ask(route, mailto);
        assert_eq!(status, 400, "{route}: {body}");
    }

    child.kill().ok();
}

const UNKNOWN: &str = "4b1d0000-0000-4000-8000-00000000dead";

/// `POST /library/nodes` answers each name as `/library/node` does, keyed
/// by the name asked, but for whether it opens, which it does not read: a
/// message with its author and its document, a conversation with the
/// people it is named after, a group of the config. A name of nothing
/// here is absent, and so is a handle, which lives nowhere.
/// `POST /library/above` answers what each is under: a message, its
/// document and what that is under.
#[test]
fn nodes_are_answered_by_name_as_the_tree_answers_one() {
    use sqlx::{ConnectOptions, Connection};
    let root = tempfile::tempdir().unwrap();
    datalib_search_fixture::copy_grid_index(root.path());
    std::fs::write(
        root.path().join("config.toml"),
        "[[groups]]\nid = \"google-takeout\"\ntype = \"google_takeout\"\n\n\
         [[groups]]\nid = \"chatgpt-api\"\ntype = \"chatgpt\"\n",
    )
    .unwrap();
    let (message, author, document, conversation): (String, String, String, String) =
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let mut grid = sqlx::sqlite::SqliteConnectOptions::new()
                .filename(datalib_runtime::layout::grid_index_db(root.path()))
                .read_only(true)
                .connect()
                .await
                .unwrap();
            let (message, author, document): (String, String, String) = datalib_sql::test_sql!(
                "SELECT uuid, author_handle, document_uuid FROM datalib_nodes \
                 WHERE source_id = 'chatgpt-api' AND author_handle IS NOT NULL \
                 AND is_document = 0 ORDER BY uuid LIMIT 1"
            )
            .query_as()
            .fetch_one(&mut grid)
            .await
            .unwrap();
            let (conversation,): (String,) = datalib_sql::test_sql!(
                "SELECT g.uuid FROM datalib_nodes g \
                 JOIN row_people p ON p.row_id = g.rowid \
                 WHERE g.source_id = 'google-takeout' AND g.is_document = 1 \
                 AND p.role = 'subject' ORDER BY g.uuid LIMIT 1"
            )
            .query_as()
            .fetch_one(&mut grid)
            .await
            .unwrap();
            grid.close().await.unwrap();
            (message, author, document, conversation)
        });
    let socket = Socket::new();
    let mut child = applet(&socket)
        .env(super::DATA_ROOT_ENV, root.path())
        .current_dir(root.path())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the applet");
    wait_until_ready(&mut child);
    let node = |uuid: &str| format!("datalib:node/{uuid}");
    let nowhere = node("00000000-0000-8000-8000-00000000dead");
    let handle = "mailto:picard@enterprise.org";
    let asked = [
        node(&message),
        node(&conversation),
        group("google-takeout"),
        nowhere.clone(),
        handle.to_string(),
    ];
    let (status, body) = post(
        &socket,
        "/library/nodes",
        &serde_json::json!({ "names": asked }).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let nodes = body["nodes"].as_object().expect("nodes by name");
    let mut answered: Vec<&str> = nodes.keys().map(String::as_str).collect();
    answered.sort();
    let mut wanted = [node(&message), node(&conversation), group("google-takeout")];
    wanted.sort();
    assert_eq!(answered, wanted, "{body}");

    let said = &nodes[&node(&message)];
    assert_eq!(said["indexed"], true, "{said}");
    assert_eq!(said["author"].as_str(), Some(author.as_str()), "{said}");
    assert_eq!(said["doc"].as_str(), Some(document.as_str()), "{said}");
    assert!(said["mark"].is_string(), "led by its source's mark: {said}");
    let people = nodes[&node(&conversation)]["people"].as_array();
    assert!(
        people.is_some_and(|p| !p.is_empty()),
        "a conversation named after its people carries them: {body}"
    );
    assert_eq!(nodes[&group("google-takeout")]["group"], "google-takeout");
    assert!(nodes[&group("google-takeout")].get("indexed").is_none());

    for name in [node(&message), node(&conversation), group("google-takeout")] {
        let (status, one) = get(&socket, &format!("/library/node?node={name}"), Some(SECRET));
        assert_eq!(status, 200, "{name}: {one}");
        let mut one = one["node"].clone();
        let mut batch = nodes[&name].clone();
        one.as_object_mut().unwrap().remove("has_children");
        batch.as_object_mut().unwrap().remove("has_children");
        assert_eq!(batch, one, "{name}");
    }

    let (status, body) = post(
        &socket,
        "/library/above",
        &serde_json::json!({
            "uuids": [message, conversation, "00000000-0000-8000-8000-00000000dead"]
        })
        .to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let above = |uuid: &str| -> Vec<String> {
        serde_json::from_value(body["above"][uuid].clone()).unwrap_or_default()
    };
    let data_of = |id: &str| datalib_uri::library::source_data_uuid(id).to_string();
    let of_message = above(&message);
    assert!(of_message.contains(&document), "{body}");
    assert!(of_message.contains(&data_of("chatgpt-api")), "{body}");
    assert!(
        !of_message.contains(&message),
        "a message is no place: {body}"
    );
    let of_conversation = above(&conversation);
    assert!(of_conversation.contains(&conversation), "{body}");
    assert!(
        of_conversation.contains(&data_of("google-takeout")),
        "{body}"
    );
    assert!(!of_conversation.contains(&document), "{body}");
    assert_eq!(
        body["above"].as_object().map(|o| o.len()),
        Some(2),
        "{body}"
    );

    let too_many: Vec<String> = (0..501).map(|_| nowhere.clone()).collect();
    let (status, body) = post(
        &socket,
        "/library/nodes",
        &serde_json::json!({ "names": too_many }).to_string(),
    );
    assert_eq!(status, 400, "{body}");
    child.kill().ok();
}

/// A node with no name is called by the first line of its text wherever
/// it is shown: `/library/node` labels it as a level of the tree would
/// (`places::label`), so a pin of it is titled by its text, not its kind.
/// Every TNG node has a name, so the Drive comment threads' names are
/// cleared in this test's copy of the index.
#[test]
fn a_node_with_no_name_is_called_by_its_text_alone_too() {
    use sqlx::{ConnectOptions, Connection};
    let root = tempfile::tempdir().unwrap();
    datalib_search_fixture::copy_grid_index(root.path());
    std::fs::write(
        root.path().join("config.toml"),
        "[[groups]]\nid = \"google-drive\"\ntype = \"google_drive\"\n",
    )
    .unwrap();
    let unnamed: Vec<(String, String, String)> =
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let mut grid = sqlx::sqlite::SqliteConnectOptions::new()
                .filename(datalib_runtime::layout::grid_index_db(root.path()))
                .connect()
                .await
                .unwrap();
            let rows = datalib_sql::test_sql!(
                "SELECT uuid, kind, preview FROM datalib_nodes \
                 WHERE source_id = 'google-drive' AND kind = 'Google Doc Comment' \
                 AND name IS NOT NULL AND preview != ''"
            )
            .query_as()
            .fetch_all(&mut grid)
            .await
            .unwrap();
            datalib_sql::test_sql!(
                "UPDATE datalib_nodes SET name = NULL \
                 WHERE source_id = 'google-drive' AND kind = 'Google Doc Comment'"
            )
            .query()
            .execute(&mut grid)
            .await
            .unwrap();
            grid.close().await.unwrap();
            rows
        });
    assert!(
        !unnamed.is_empty(),
        "the TNG Drive corpus has comment threads, now with no name"
    );
    let socket = Socket::new();
    let mut child = applet(&socket)
        .env(super::DATA_ROOT_ENV, root.path())
        .current_dir(root.path())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the applet");
    wait_until_ready(&mut child);
    for (uuid, kind, preview) in unnamed {
        let (status, body) = get(
            &socket,
            &format!("/library/node?node=datalib:node/{uuid}"),
            Some(SECRET),
        );
        assert_eq!(status, 200, "{body}");
        let first = datalib_etl_render::title::first_line_name(&preview).unwrap();
        assert_eq!(body["node"]["label"], first, "{kind} {uuid}");
        assert_eq!(
            body["node"]["label"].as_str(),
            Some(
                datalib_unified_grid_and_search_index::places::label(None, Some(&preview), &kind)
                    .as_str()
            )
        );
    }
    child.kill().ok();
}

/// The places map's tiles over the TNG fixture: every cell's count is what
/// a search for `h3:<cell>` finds, with and without a filter, and with the
/// recorded tracks that went through it or without. Zoomed in past the
/// hexagons those are held in, they are drawn in the same ones. The
/// located photos, three in San Francisco and one in France, are all
/// labelled in the world's one tile, a city tile labels only its three,
/// and `bbox:` over the city finds those three. The numbers are pinned to
/// `kind:Photo` so that a row of another kind given a place does not move
/// them.
#[test]
fn a_tiles_counts_are_what_their_cell_searches_find() {
    let root = tempfile::tempdir().unwrap();
    datalib_search_fixture::copy_grid_index(root.path());
    let socket = Socket::new();
    let mut child = applet(&socket)
        .env(super::DATA_ROOT_ENV, root.path())
        .current_dir(root.path())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the applet");
    wait_until_ready(&mut child);
    let found = |q: &str| -> i64 {
        let (status, body) = get(
            &socket,
            &format!("/search?q={}&limit=1", percent_encoded(q)),
            Some(SECRET),
        );
        assert_eq!(status, 200, "{q}: {body}");
        body["total"].as_i64().unwrap()
    };
    let layer = |with_tracks: bool, layer: &str, tile: datalib_h3_tiles::TileId, q: &str| {
        let path = format!(
            "/cells/{}/{}/{}?tracks={with_tracks}&q={}",
            tile.z,
            tile.x,
            tile.y,
            percent_encoded(q)
        );
        let (head, body) = get_bytes(&socket, &path);
        assert_eq!(
            status_of(&head),
            200,
            "{path}: {}",
            String::from_utf8_lossy(&body)
        );
        datalib_h3_tiles::read_layer(&body, layer).expect("a tile")
    };
    let labels = |tile, q: &str| layer(false, datalib_h3_tiles::LABELS_LAYER, tile, q);
    let numbers = |tile, q: &str| layer(true, datalib_h3_tiles::LABELS_LAYER, tile, q);
    let tracks = |tile, q: &str| layer(true, datalib_h3_tiles::TRACKS_LAYER, tile, q);

    let world = datalib_h3_tiles::TileId::new(0, 0, 0).unwrap();
    let city = datalib_h3_tiles::TileId::containing(37.79, -122.40, 12).unwrap();
    for tile in [world, city] {
        for filter in ["-kind:\"GPX Track\" -kind:\"GPX Route\" ", "kind:Photo "] {
            let cells = labels(tile, filter.trim());
            assert!(!cells.is_empty(), "{tile:?} {filter:?}");
            for (cell, n) in cells {
                assert_eq!(found(&format!("{filter}h3:{cell}")), n, "{filter}{cell}");
            }
        }
    }

    let four_days = "after:2368-03-02T00:00:00-08:00 before:2368-03-06T00:00:00-08:00 ";
    for (tile, filter, most) in [
        (world, "", 8),
        (city, "", 2),
        (city, four_days, 1),
        (city, "under:nowhere ", 0),
    ] {
        let cells = tracks(tile, filter.trim());
        assert_eq!(
            cells.iter().map(|(_, n)| *n).max().unwrap_or(0),
            most,
            "{tile:?} {filter:?}"
        );
        for (cell, n) in cells.iter().take(20) {
            let of = |kind| found(&format!("{filter}kind:\"{kind}\" h3:{cell}"));
            assert_eq!(of("GPX Track") + of("GPX Route"), *n, "{filter}{cell}");
        }
    }
    let at_the_bridge = |z| datalib_h3_tiles::TileId::containing(37.8110, -122.4775, z).unwrap();
    let held: Vec<_> = tracks(at_the_bridge(14), "");
    let closer = tracks(at_the_bridge(19), "");
    assert!(!closer.is_empty());
    for cell in &closer {
        assert!(held.contains(cell), "{cell:?} is none of {held:?}");
    }

    // The number in a hexagon counts both, also where the photo's hexagon is
    // smaller than the ones the tracks past it are held in.
    let by_a_photo = datalib_h3_tiles::TileId::containing(37.8080, -122.4750, 17).unwrap();
    let photo_and_tracks = numbers(by_a_photo, "");
    assert!(
        photo_and_tracks.iter().any(|(_, n)| *n > 1),
        "{photo_and_tracks:?}"
    );
    for tile in [world, city, at_the_bridge(14), by_a_photo] {
        for filter in ["", "kind:Photo ", four_days] {
            let cells = numbers(tile, filter.trim());
            for (cell, n) in cells.iter().take(30) {
                assert_eq!(found(&format!("{filter}h3:{cell}")), *n, "{filter}{cell}");
            }
        }
    }
    let photos_alone: i64 = labels(city, "").iter().map(|(_, n)| n).sum();
    let with_tracks: i64 = numbers(city, "").iter().map(|(_, n)| n).sum();
    assert!(with_tracks > photos_alone, "{with_tracks} {photos_alone}");

    let mut photos: Vec<i64> = labels(world, "kind:Photo")
        .iter()
        .map(|(_, n)| *n)
        .collect();
    photos.sort();
    assert_eq!(photos, [1, 3]);
    let in_city = labels(city, "kind:Photo");
    assert_eq!(
        in_city.iter().map(|(_, n)| n).sum::<i64>(),
        3,
        "{in_city:?}"
    );
    assert!(labels(city, "kind:Email").is_empty());
    assert_eq!(found("kind:Photo bbox:-122.6,37.6,-122.3,37.9"), 3);

    let (bad, _) = get_bytes(&socket, "/cells/1/2/0?q=");
    assert_eq!(status_of(&bad), 400);
    // A kind no node has is found out from the library, not from the words:
    // it was answered 500, and the map drew "Internal Server Error".
    let (refused, why) = get_bytes(&socket, "/cells/0/0/0?q=kind:Bogus");
    assert_eq!(status_of(&refused), 400);
    let why = String::from_utf8_lossy(&why);
    assert!(why.contains("Bogus"), "{why}");
    child.kill().ok();
}

/// A library's tree over the TNG fixture, a level at a time, as the
/// Library route reads it: the email source's top is its account, a place
/// with places below it, and the account's places are its labels, with no
/// thread or message among them; only Missions has labels below it. A
/// Notion page is a place and a document.
#[test]
fn places_list_a_library_a_level_at_a_time() {
    let root = tempfile::tempdir().unwrap();
    datalib_search_fixture::copy_grid_index(root.path());
    std::fs::write(
        root.path().join("config.toml"),
        "[[groups]]\nid = \"tng_email\"\ntype = \"mbox\"\n\n\
         [[groups]]\nid = \"notion\"\ntype = \"notion\"\n",
    )
    .unwrap();
    let data = |id: &str| {
        format!(
            "datalib:node/{}",
            datalib_uri::library::source_data_uuid(id)
        )
    };
    let socket = Socket::new();
    let mut child = applet(&socket)
        .env(super::DATA_ROOT_ENV, root.path())
        .current_dir(root.path())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the applet");
    wait_until_ready(&mut child);
    let level = |node: &str| -> Vec<serde_json::Value> {
        let (status, body) = get(
            &socket,
            &format!("/library/children?node={node}"),
            Some(SECRET),
        );
        assert_eq!(status, 200, "{node}: {body}");
        body["children"].as_array().unwrap().clone()
    };
    let uuid_of = |c: &serde_json::Value| -> String {
        c["name"]
            .as_str()
            .and_then(|n| n.strip_prefix("datalib:node/"))
            .unwrap()
            .to_string()
    };

    let top = level(&data("tng_email"));
    assert_eq!(top.len(), 1, "{top:?}");
    assert_eq!(top[0]["kind"], "Email Account");
    assert_eq!(top[0]["has_children"], true);
    let account = uuid_of(&top[0]);

    let labels = level(&format!("datalib:node/{account}"));
    assert!(labels.len() > 2, "{labels:?}");
    for label in &labels {
        assert_eq!(label["kind"], "Email Label", "{label}");
        let nested = label["label"] == "Missions";
        assert_eq!(label["has_children"], nested, "{label}");
    }

    // A Notion page is a place and a document.
    assert!(
        level(&data("notion"))
            .iter()
            .any(|p| p["doc"].as_str().is_some()),
        "a Notion page in the tree"
    );

    // A label's list is the threads filed under it, each once.
    let inbox = uuid_of(labels.iter().find(|p| p["label"] == "Inbox").unwrap());
    let inbox = inbox.as_str();
    let (status, body) = get(
        &socket,
        &format!("/search?q=at:{inbox}%20is:document"),
        Some(SECRET),
    );
    assert_eq!(status, 200, "{body}");
    let mut listed: Vec<&str> = body["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["uuid"].as_str().unwrap())
        .collect();
    listed.sort();
    let (status, filed) = post(
        &socket,
        "/sql",
        &serde_json::json!({
            "store": "unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite",
            "sql": format!(
                "SELECT DISTINCT node_uuid FROM node_filings WHERE under_uuid = '{inbox}' ORDER BY 1"
            ),
        })
        .to_string(),
    );
    assert_eq!(status, 200, "{filed}");
    let filed: Vec<&str> = filed["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r[0].as_str().unwrap())
        .collect();
    assert!(
        !listed.is_empty() && listed == filed,
        "{listed:?} {filed:?}"
    );
    child.kill().ok();
}

/// The TNG Drive opens onto its folders: My Drive, the shared drive and
/// a folder shared with the account at the top, beside the `People` that
/// holds the account's card, each folder inside the
/// one above it, and each Doc in its folder, or filed under its second
/// one or under the folder a shortcut to it is in. A Doc shared with the
/// account in no folder it can see sits in its shortcut's folder. Before,
/// a Doc sat in a nameless folder of one level, and a shortcut put it
/// nowhere. A Doc opens onto its headings, down to the last.
#[test]
fn a_drive_opens_onto_its_folders() {
    let root = tempfile::tempdir().unwrap();
    datalib_search_fixture::copy_grid_index(root.path());
    let socket = Socket::new();
    let mut child = applet(&socket)
        .env(super::DATA_ROOT_ENV, root.path())
        .env(super::SEARCH_NOW_ENV, "2400-01-01T00:00:00Z")
        .current_dir(root.path())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the applet");
    wait_until_ready(&mut child);
    let sql = |sql: &str| {
        let (status, body) = post(
            &socket,
            "/sql",
            &serde_json::json!({
                "store": "unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite",
                "sql": sql,
            })
            .to_string(),
        );
        assert_eq!(status, 200, "{body}");
        body["rows"].as_array().unwrap().clone()
    };
    let tops: Vec<(String, String)> = sql(&format!(
        "SELECT kind, name FROM datalib_nodes \
         WHERE source_id = 'google-drive' AND is_place AND parent_uuid = '{}' ORDER BY name",
        datalib_uri::library::source_data_uuid("google-drive")
    ))
    .iter()
    .map(|r| (r[0].as_str().unwrap().into(), r[1].as_str().unwrap().into()))
    .collect();
    assert_eq!(
        tops,
        [
            ("Shared Drive", "Enterprise-D Engineering"),
            ("Folder", "Geordi's notes"),
            ("Folder", "My Drive"),
            ("People", "People"),
        ]
        .map(|(k, n)| (k.to_string(), n.to_string()))
    );
    let place = |kind: &str, name: &str| {
        sql(&format!(
            "SELECT uuid FROM datalib_nodes WHERE source_id = 'google-drive' \
             AND kind = '{kind}' AND name = '{}'",
            name.replace('\'', "''")
        ))[0][0]
            .as_str()
            .unwrap()
            .to_string()
    };
    let doc = |title: &str| {
        sql(&format!(
            "SELECT uuid FROM datalib_nodes WHERE kind = 'Google Doc' AND name = '{}'",
            title.replace('\'', "''")
        ))[0][0]
            .as_str()
            .unwrap()
            .to_string()
    };
    let rows = |path: &str, key: &str| {
        let (status, body) = get(&socket, path, Some(SECRET));
        assert_eq!(status, 200, "{body}");
        body[key].as_array().unwrap().clone()
    };
    // The folders in a folder, by name, and the Docs at it, by uuid.
    let holds = |uuid: &str| {
        let folders = rows(
            &format!("/library/children?node=datalib:node/{uuid}"),
            "children",
        )
        .iter()
        .filter(|p| p["kind"] == "Folder")
        .map(|p| {
            (
                "Folder".to_string(),
                p["label"].as_str().unwrap().to_string(),
            )
        })
        .collect::<Vec<_>>();
        let docs = rows(
            &format!("/search?q=at:{uuid}%20kind:%22Google%20Doc%22"),
            "rows",
        );
        let docs = docs.iter().map(|d| {
            (
                "Google Doc".to_string(),
                d["uuid"].as_str().unwrap().to_string(),
            )
        });
        folders.into_iter().chain(docs).collect::<Vec<_>>()
    };
    let folder = |name: &str| ("Folder".to_string(), name.to_string());
    let a_doc = |title: &str| ("Google Doc".to_string(), doc(title));

    let my_drive = place("Folder", "My Drive");
    assert_eq!(
        holds(&my_drive),
        vec![
            folder("Captain's logs"),
            folder("Ready room"),
            folder("Senior staff")
        ]
    );
    assert_eq!(
        holds(&place("Folder", "Captain's logs")),
        vec![folder("Stardate 41000s")]
    );
    let log = a_doc("Captain's log, stardate 41153.7");
    assert_eq!(
        holds(&place("Folder", "Stardate 41000s")),
        vec![log.clone()]
    );
    let sorted = |mut v: Vec<(String, String)>| {
        v.sort();
        v
    };
    assert_eq!(
        sorted(holds(&place("Folder", "Ready room"))),
        sorted(vec![log.clone(), a_doc("Engineering notes")])
    );
    let senior_staff = place("Folder", "Senior staff");
    assert_eq!(
        sorted(holds(&senior_staff)),
        sorted(vec![
            log,
            a_doc("Warp core maintenance schedule"),
            a_doc("Duty roster")
        ])
    );
    let duty_roster_place = sql("SELECT place_uuid FROM datalib_nodes \
         WHERE kind = 'Google Doc' AND name = 'Duty roster'");
    assert_eq!(
        duty_roster_place[0][0].as_str(),
        Some(senior_staff.as_str())
    );
    assert_eq!(
        holds(&place("Shared Drive", "Enterprise-D Engineering")),
        vec![folder("Engineering")]
    );
    assert_eq!(
        holds(&place("Folder", "Engineering")),
        vec![folder("Warp core")]
    );
    assert_eq!(
        holds(&place("Folder", "Warp core")),
        vec![a_doc("Warp core maintenance schedule")]
    );
    assert_eq!(
        holds(&place("Folder", "Geordi's notes")),
        vec![a_doc("Engineering notes")]
    );
    let names = |uuid: &str| -> Vec<String> {
        let children = rows(
            &format!("/library/children?node=datalib:node/{uuid}"),
            "children",
        );
        let label = |c: &serde_json::Value| c["label"].as_str().unwrap().to_string();
        children.iter().map(label).collect()
    };
    assert_eq!(
        names(&senior_staff),
        ["Away team briefing", "Duty roster", "Ten Forward stores"],
        "a folder lists its files by name"
    );
    assert_eq!(
        names(&doc("Engineering notes")),
        ["Warp core", "Holodeck"],
        "and a Doc its headings as they are written"
    );
    assert_eq!(
        names(&doc("Captain's log, stardate 41153.7")),
        ["Away team"],
        "less one that says the Doc's title again"
    );
    child.kill().ok();
}

fn percent_encoded(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// `datalib-applet search` prints what `/search` answers, for the same
/// root and the same parameters, byte for byte as JSON: structured terms,
/// paging and sort, an address, words, a `tab` it no longer has, and a
/// refusal. It exits 1 on the refusal, saying why on stderr.
#[test]
fn the_search_command_answers_what_the_search_box_gets() {
    let root = tempfile::tempdir().unwrap();
    datalib_search_fixture::materialize_root(root.path());
    let socket = Socket::new();
    let mut server = applet(&socket)
        .env(super::DATA_ROOT_ENV, root.path())
        .current_dir(root.path())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the applet");
    wait_until_ready(&mut server);

    let searches: &[(&str, &[(&str, &str)])] = &[
        ("", &[("limit", "3")]),
        (
            "is:document",
            &[("limit", "2"), ("offset", "2"), ("sort", "created_at:asc")],
        ),
        ("picard@enterprise.starfleet", &[("limit", "5")]),
        ("enterprise semantic:off", &[("limit", "5")]),
        ("enterprise", &[("tab", "words"), ("limit", "5")]),
        ("frm:picard", &[]),
    ];
    for (q, params) in searches {
        let mut path = format!("/search?q={}", percent_encoded(q));
        let mut cli = search_command(root.path(), q);
        for (key, value) in *params {
            path.push_str(&format!("&{key}={}", percent_encoded(value)));
            cli.arg(format!("--{key}")).arg(value);
        }
        let (status, served) = get(&socket, &path, Some(SECRET));
        assert_eq!(status, 200, "{served}");
        let out = cli.output().expect("run the search command");
        let printed: serde_json::Value =
            serde_json::from_slice(&out.stdout).expect("the search command prints JSON");
        assert_eq!(printed, served, "{q:?} {params:?}");
        let refused = !served["refused"].as_array().is_none_or(Vec::is_empty);
        let rows = served["rows"].as_array().map_or(0, Vec::len);
        assert!(
            refused || rows > 0,
            "{q:?} found nothing, so it compares nothing"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(if refused { 1 } else { 0 }),
            "{stderr}"
        );
        if refused {
            assert!(
                stderr.contains("`frm:`") || stderr.contains("`tab` is gone"),
                "{stderr}"
            );
        }
    }
    server.kill().ok();
}

/// A path that is not a data root is an error naming what is missing, not
/// an empty answer an agent would read as "nothing matched".
#[test]
fn the_search_command_refuses_a_directory_with_no_index() {
    let empty = tempfile::tempdir().unwrap();
    let out = search_command(empty.path(), "")
        .output()
        .expect("run the search command");
    assert_eq!(out.status.code(), Some(1));
    assert!(
        out.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("has no grid index"), "{stderr}");
}

/// What a person said in the Annotations app is found beside what the
/// sources said, read when the search runs: `label:` finds a thing filed
/// under a label and under every label that label is inside, `rating:`
/// its stars, `pick:` its thumbs, `comment:` the words said of it, and a
/// label on a contact finds what every handle of theirs took part in. An
/// agent's suggestion nobody has said Yes to finds nothing.
#[test]
fn a_search_finds_what_a_person_said_beside_the_sources() {
    let root = tempfile::tempdir().unwrap();
    datalib_search_fixture::copy_grid_index(root.path());
    let search = |q: &str| -> Vec<serde_json::Value> {
        let out = search_command(root.path(), q)
            .args(["--limit", "100000"])
            .output()
            .expect("run the search command");
        assert!(
            out.status.success(),
            "{q}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let body: serde_json::Value = serde_json::from_slice(&out.stdout).expect("JSON");
        body["rows"].as_array().cloned().unwrap_or_default()
    };
    let documents: Vec<String> = search("is:document")
        .iter()
        .map(|r| r["uuid"].as_str().unwrap().to_string())
        .collect();
    assert!(documents.len() >= 2, "the fixture has documents to file");
    let (page, other) = (documents[0].clone(), documents[1].clone());
    let riker_handle = "email:riker@enterprise.starfleet";
    let riker = tokio::runtime::Runtime::new().unwrap().block_on(async {
        let contacts = datalib_contacts::Store::open(&datalib_contacts::store_path(root.path()))
            .await
            .unwrap();
        let riker = contacts
            .create(
                "Will Riker",
                &[datalib_handle::Handle::parse(riker_handle).unwrap()],
            )
            .await
            .unwrap();
        contacts.close().await;
        let store = datalib_annotations::Store::open(root.path()).await.unwrap();
        let outer = store.make_label("Theorists", None).await.unwrap().unwrap();
        let inner = store
            .make_label("Warp field theory", Some(&outer))
            .await
            .unwrap()
            .unwrap();
        let by = |uuid: &str| datalib_annotations::LabelRef {
            label_uuid: Some(uuid.to_string()),
            ..Default::default()
        };
        let doc = format!("datalib:node/{page}");
        store
            .file(std::slice::from_ref(&doc), &by(&inner), Some(true), &[])
            .await
            .unwrap()
            .unwrap();
        store
            .rate(&[format!("datalib:node/{other}")], Some(5), &[])
            .await
            .unwrap()
            .unwrap();
        store
            .pick(std::slice::from_ref(&doc), Some(1), &[])
            .await
            .unwrap()
            .unwrap();
        store
            .comment(&doc, "Engage at warp nine", None)
            .await
            .unwrap()
            .unwrap();
        let officers = datalib_annotations::LabelRef {
            label: Some("Bridge officers".into()),
            ..Default::default()
        };
        store
            .file(
                &[format!("datalib:contact/{riker}")],
                &officers,
                Some(true),
                &[],
            )
            .await
            .unwrap()
            .unwrap();
        let suggested: datalib_annotations::Proposals = serde_json::from_value(serde_json::json!({
            "agent": "claude-test",
            "annotations": [{"target": format!("datalib:node/{other}"), "kind": "filing",
                             "label": "Suggested only"}],
        }))
        .unwrap();
        store.propose(&suggested).await.unwrap().unwrap();
        store.close().await;
        riker
    });
    let in_docs = |rows: &[serde_json::Value]| -> std::collections::BTreeSet<String> {
        rows.iter()
            .map(|r| r["document_uuid"].as_str().unwrap().to_string())
            .collect()
    };
    let filed = search("label:\"Warp field theory\"");
    assert!(!filed.is_empty(), "the filed document's rows are found");
    assert_eq!(in_docs(&filed), [page.clone()].into());
    assert_eq!(
        in_docs(&search("label:Theorists")),
        [page.clone()].into(),
        "a label finds what is filed under the labels inside it"
    );
    assert!(
        search("pick:up -label:\"Warp field theory\"").is_empty(),
        "and `-label:` leaves it out"
    );
    assert!(in_docs(&search("rating:>=5")).contains(&other));
    assert!(!in_docs(&search("rating:5")).contains(&page));
    assert_eq!(in_docs(&search("pick:up")), [page.clone()].into());
    assert_eq!(
        in_docs(&search("comment:\"warp nine\"")),
        [page.clone()].into()
    );
    assert!(search("comment:tribbles").is_empty());
    assert!(
        search("label:\"Suggested only\"").is_empty(),
        "an agent's suggestion is no one's until Yes"
    );
    let theirs = search(&format!("with:contact:{riker}"));
    assert!(
        !theirs.is_empty(),
        "Riker took part in nothing here, so this checks nothing"
    );
    let labelled = search("label:\"Bridge officers\"");
    let uuids = |rows: &[serde_json::Value]| -> std::collections::BTreeSet<String> {
        rows.iter()
            .map(|r| r["uuid"].as_str().unwrap().to_string())
            .collect()
    };
    assert!(
        uuids(&theirs).is_subset(&uuids(&labelled)),
        "a label on a contact finds what their handles took part in"
    );
}

/// What a source said of a document that a person's annotations say too,
/// its labels, is read off the index's terms for the Annotations card;
/// what no source annotates, a contact, says nothing.
#[test]
fn what_the_sources_said_of_a_thing_is_read_off_its_terms() {
    let root = tempfile::tempdir().unwrap();
    datalib_search_fixture::copy_grid_index(root.path());
    let socket = Socket::new();
    let mut child = applet(&socket)
        .env(super::DATA_ROOT_ENV, root.path())
        .current_dir(root.path())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the applet");
    wait_until_ready(&mut child);
    let (status, labelled) = post(
        &socket,
        "/sql",
        &serde_json::json!({
            "store": "unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite",
            "sql": "SELECT g.document_uuid, v.value FROM datalib_nodes g \
                    JOIN terms t ON t.row_id = g.rowid JOIN vals v ON v.val_id = t.val_id \
                    WHERE t.kind = 8 ORDER BY 1, 2 LIMIT 1",
        })
        .to_string(),
    );
    assert_eq!(status, 200, "{labelled}");
    let thread = labelled["rows"][0][0]
        .as_str()
        .expect("a document a source filed under a label")
        .to_string();
    let label = labelled["rows"][0][1].as_str().unwrap().to_string();
    let doc = format!("datalib:node/{thread}");
    let contact = "datalib:contact/4b1d0000-0000-4000-8000-000000000005";
    let (status, said) = post(
        &socket,
        "/said_by_sources",
        &serde_json::json!({ "targets": [doc, contact] }).to_string(),
    );
    assert_eq!(status, 200, "{said}");
    let of_doc = said["said"][&doc].as_array().unwrap();
    assert!(
        of_doc.iter().any(|s| s["kind"] == "label"
            && s["value"] == label.as_str()
            && s["source_id"].is_string()),
        "{said}"
    );
    assert_eq!(said["said"][contact], serde_json::json!([]));
    child.kill().ok();
}
