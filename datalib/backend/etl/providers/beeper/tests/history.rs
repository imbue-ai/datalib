//! The history pass run against the TNG fixture and a fake Beeper Client
//! API on a local port: which pages it asks for, which chats it records
//! the start of, what it does when a chat or the token fails, and which
//! environment variable it reads its token from.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use axum::http::{HeaderMap, StatusCode, Uri};
use datalib_etl::doltlite_raw as dr;
use datalib_etl::progress::Progress;
use datalib_etl::run_problems::{self, RunProblems};
use datalib_etl::stop::StopFlag;
use datalib_etl_beeper::history::{self, Api};
use datalib_etl_beeper::ingest::{self, RawDb};
use datalib_etl_beeper_config::BeeperSync;
use datalib_sql::test_sql;

const DATA: &str = "!tng-data:ba_TNG.local-signal.localhost";
const CRUSHER: &str = "!tng-crusher:ba_TNG.local-signal.localhost";
const RIKER: &str = "!tng-gchat-riker:beeper.local";
const SPACE: &str = "!tng-internal-space:beeper.local";
const TOKEN: &str = "tng-token";

/// A page newer than every fixture message, with a cursor to an older one.
const NEWER: &str =
    r#"{"items":[{"timestamp":"2030-01-01T00:00:00.000Z"}],"hasMore":true,"oldestCursor":"c1"}"#;
/// The chat's first page: nothing older.
const FIRST: &str = r#"{"items":[{"timestamp":"2020-01-01T00:00:00.000Z"}],"hasMore":false}"#;
/// A page older than every fixture message, with more before it.
const OLDER: &str =
    r#"{"items":[{"timestamp":"2000-01-01T00:00:00.000Z"}],"hasMore":true,"oldestCursor":"c0"}"#;
/// Beeper still fetching the page.
const FETCHING: &str = r#"{"items":[],"hasMore":true}"#;

/// How the fake answers one request: given its path and query, and how
/// many times that exact one was asked before, the status and the body.
type Answer = dyn Fn(&str, usize) -> (StatusCode, &'static str) + Send + Sync;

/// The Beeper Client API as the pass uses it, on a port of its own:
/// `/v1/accounts`, and each chat's pages as `answer` says. As in Beeper,
/// `/v1/info` answers anyone, and every other request without the token
/// is refused.
struct FakeBeeper {
    url: String,
    calls: Arc<Mutex<Vec<String>>>,
}

impl FakeBeeper {
    async fn start(
        answer: impl Fn(&str, usize) -> (StatusCode, &'static str) + Send + Sync + 'static,
    ) -> Self {
        let answer: Arc<Answer> = Arc::new(answer);
        let calls = Arc::new(Mutex::new(Vec::<String>::new()));
        let logged = calls.clone();
        let app = axum::Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
            let answer = answer.clone();
            let calls = logged.clone();
            async move {
                let call = uri
                    .path_and_query()
                    .map_or(String::new(), |p| p.to_string());
                let before = {
                    let mut calls = calls.lock().unwrap();
                    let before = calls.iter().filter(|c| **c == call).count();
                    calls.push(call.clone());
                    before
                };
                if uri.path() == "/v1/info" {
                    return (StatusCode::OK, r#"{"app":{"name":"Beeper"}}"#);
                }
                let bearer = headers.get("authorization").and_then(|v| v.to_str().ok());
                if bearer != Some(&format!("Bearer {TOKEN}")) {
                    return (StatusCode::UNAUTHORIZED, r#"{"message":"Unauthorized"}"#);
                }
                if uri.path() == "/v1/accounts" {
                    return (StatusCode::OK, "[]");
                }
                answer(&call, before)
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self { url, calls }
    }

    fn api(&self, token: &str) -> Api {
        let mut api = Api::new(&self.url, token.to_string()).expect("client");
        api.retry_delay = Duration::ZERO;
        api
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn calls_for(&self, room: &str) -> usize {
        let encoded = format!("/v1/chats/{}/", urlencode(room));
        self.calls()
            .iter()
            .filter(|c| c.starts_with(&encoded))
            .count()
    }
}

/// Answers each chat's newest page with `NEWER`, the page before it with
/// `FIRST`, and every page of the chats in `missing` with a 404.
fn to_the_start(
    missing: &'static [&'static str],
) -> impl Fn(&str, usize) -> (StatusCode, &'static str) {
    move |call, _| {
        if missing.iter().any(|room| call.contains(&urlencode(room))) {
            (StatusCode::NOT_FOUND, r#"{"message":"Chat not found"}"#)
        } else if call.contains("cursor=") {
            (StatusCode::OK, FIRST)
        } else {
            (StatusCode::OK, NEWER)
        }
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    beeper: PathBuf,
    raw: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let beeper = dir.path().join("BeeperTexts");
        let staged = PathBuf::from(std::env::var("BEEPER_TNG_INDEX_DB").expect("set by BUILD"));
        copy_tree(staged.parent().expect("index.db's directory"), &beeper);
        let raw = dir.path().join("ingest");
        std::fs::create_dir_all(&raw).expect("mkdir ingest");
        Self {
            _dir: dir,
            beeper,
            raw,
        }
    }

    /// One history pass and, when `mirror`, the copy that follows it, as
    /// the step runs them, and the commit that ends the run: the history
    /// pass's result.
    async fn sync(&self, api: &Api, mirror: bool) -> Result<Result<history::Summary>> {
        let db = RawDb::open(&dr::db_path_for(&self.raw)).await?;
        let index_db = self.beeper.join("index.db");
        let store = &db;
        let index_db = &index_db;
        let ran = run_problems::collecting(
            db.pool(),
            &StopFlag::new(),
            &datalib_time::IsoOffsetTimestamp::now_local(),
            |found: RunProblems| async move {
                let pass = history::fetch(
                    index_db,
                    store,
                    api,
                    &Progress::noop(),
                    &found,
                    &StopFlag::new(),
                )
                .await;
                if mirror {
                    ingest::fetch(&self.beeper, store, false, &Progress::noop(), &found).await?;
                }
                Ok(pass)
            },
        )
        .await;
        if ran.is_ok() {
            dr::commit_run(db.pool(), "test: beeper download").await?;
        }
        db.close().await;
        ran
    }

    async fn starts(&self) -> Result<Vec<String>> {
        let db = RawDb::open(&dr::db_path_for(&self.raw)).await?;
        let rows = test_sql!("SELECT room_id FROM beeper_history_starts ORDER BY room_id")
            .query_scalar()
            .fetch_all(db.pool())
            .await;
        db.close().await;
        Ok(rows?)
    }

    async fn problems(&self) -> Result<Vec<String>> {
        let db = RawDb::open(&dr::db_path_for(&self.raw)).await?;
        let rows = test_sql!("SELECT scope_key FROM problems ORDER BY scope_key")
            .query_scalar()
            .fetch_all(db.pool())
            .await;
        db.close().await;
        Ok(rows?)
    }
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("mkdir");
    for entry in std::fs::read_dir(from).expect("read fixture dir") {
        let entry = entry.expect("fixture entry");
        let dest = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_tree(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), &dest).expect("copy fixture file");
            let mut perms = std::fs::metadata(&dest).expect("stat").permissions();
            perms.set_mode(0o644);
            std::fs::set_permissions(&dest, perms).expect("chmod");
        }
    }
}

/// Every chat is paged to its start and recorded, but Beeper's own space,
/// which the API lists no messages for; a chat the API refuses is a
/// problem on that chat alone.
#[tokio::test(flavor = "multi_thread")]
async fn each_chat_is_paged_to_its_start() -> Result<()> {
    let f = Fixture::new();
    let beeper = FakeBeeper::start(to_the_start(&[CRUSHER])).await;
    let summary = f.sync(&beeper.api(TOKEN), true).await??;

    assert_eq!(beeper.calls_for(DATA), 2, "{:?}", beeper.calls());
    assert_eq!(beeper.calls_for(SPACE), 0);
    assert_eq!(
        (summary.chats, summary.starts_reached, summary.failed),
        (4, 4, 1)
    );
    let starts = f.starts().await?;
    assert!(starts.contains(&DATA.to_string()) && !starts.contains(&CRUSHER.to_string()));
    assert_eq!(
        f.problems().await?,
        vec![format!("{}:{CRUSHER}", history::HISTORY_STARTS)]
    );
    Ok(())
}

/// Once a chat's start is recorded, a later sync pages back only until a
/// page reaches the newest message the store held, here on its first
/// page; a chat whose start is not recorded still goes to its start.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_whose_start_is_recorded_stops_at_what_is_held() -> Result<()> {
    let f = Fixture::new();
    let first = FakeBeeper::start(to_the_start(&[RIKER])).await;
    f.sync(&first.api(TOKEN), true).await??;

    let again = FakeBeeper::start(|call, _| {
        (
            StatusCode::OK,
            if call.contains("cursor=") {
                FIRST
            } else {
                OLDER
            },
        )
    })
    .await;
    let summary = f.sync(&again.api(TOKEN), false).await??;
    assert_eq!(again.calls_for(DATA), 1, "{:?}", again.calls());
    assert_eq!(again.calls_for(RIKER), 2, "{:?}", again.calls());
    assert_eq!(summary.starts_reached, 1);
    assert!(
        f.problems().await?.is_empty(),
        "a chat that synced clears its problem"
    );
    Ok(())
}

/// While Beeper fetches a page it answers `hasMore` with no cursor; the
/// same page is asked for again until a cursor comes.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_beeper_is_still_fetching_is_asked_for_again() -> Result<()> {
    let f = Fixture::new();
    let first_ask_fetching = to_the_start(&[]);
    let beeper = FakeBeeper::start(move |call, before| {
        if !call.contains("cursor=") && before == 0 {
            (StatusCode::OK, FETCHING)
        } else {
            first_ask_fetching(call, before)
        }
    })
    .await;
    let summary = f.sync(&beeper.api(TOKEN), false).await??;

    assert_eq!(beeper.calls_for(DATA), 3, "{:?}", beeper.calls());
    assert_eq!(summary.starts_reached, 5);
    Ok(())
}

/// A token Beeper refuses fails the pass, once, saying where to make a new
/// one, before any chat is asked for. Asking `/v1/info` cannot tell: Beeper
/// answers it without a token.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_token_fails_the_pass() -> Result<()> {
    let f = Fixture::new();
    let beeper = FakeBeeper::start(to_the_start(&[])).await;
    let err = f
        .sync(&beeper.api("stale"), false)
        .await?
        .expect_err("refused");
    assert!(format!("{err:#}").contains("Beeper Desktop API"), "{err:#}");
    assert_eq!(beeper.calls(), ["/v1/accounts"]);
    assert!(f.starts().await?.is_empty());
    Ok(())
}

/// The token is read from the variable the settings name, or
/// `BEEPER_API_TOKEN` when they name none; an unset or empty variable
/// says what to make.
#[tokio::test(flavor = "multi_thread")]
async fn the_token_is_read_from_the_variable_the_settings_name() -> Result<()> {
    let beeper = FakeBeeper::start(to_the_start(&[])).await;
    let mut sync = BeeperSync {
        path: None,
        media: true,
        fetch_history: true,
        token_env_var: None,
        url: Some(beeper.url.clone()),
    };
    let env = |var: &str| match var {
        "BEEPER_API_TOKEN" => Some(format!("{TOKEN}\n")),
        "EMPTY" => Some(" ".to_string()),
        _ => None,
    };
    let api = history::api_for(&sync, env)?;
    assert_eq!(api.token, TOKEN);
    assert_eq!(api.base_url, beeper.url);

    sync.token_env_var = Some("EMPTY".to_string());
    let empty = history::api_for(&sync, env).expect_err("empty");
    assert!(
        format!("{empty:#}").contains("`EMPTY` holds no token"),
        "{empty:#}"
    );

    sync.token_env_var = Some("UNSET".to_string());
    sync.url = None;
    assert!(history::api_for(&sync, env).is_err());
    sync.token_env_var = None;
    assert_eq!(history::api_for(&sync, env)?.base_url, history::DESKTOP_URL);
    Ok(())
}
