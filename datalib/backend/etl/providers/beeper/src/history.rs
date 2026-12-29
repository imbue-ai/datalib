//! Before the mirror copies `index.db`, page each chat back through the
//! Beeper Client API, which the desktop app or Beeper Server serves on
//! `127.0.0.1`. Beeper fetches a chat's older
//! messages from its servers only when a client pages back through it,
//! and writes what it fetched into `index.db`, so the mirror that follows
//! copies them. `INGEST.md` §"Fetching older messages" says why and what
//! it costs.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use datalib_etl::progress::Progress;
use datalib_etl::run_problems::RunProblems;
use datalib_etl::stop::StopFlag;
use datalib_sql::sql;
use serde::Deserialize;
use sqlx::{Connection, SqliteConnection};

use datalib_etl_beeper_config::BeeperSync;

use crate::ingest::RawDb;

/// One row per chat whose first message Beeper has shown: the API
/// answered `hasMore: false` while paging back through it. Beeper's own
/// limit on how far back a network goes ends a chat's history the same
/// way.
pub const HISTORY_STARTS: &str = "beeper_history_starts";

pub const HISTORY_STARTS_DDL: &str = "CREATE TABLE IF NOT EXISTS beeper_history_starts (
    room_id TEXT PRIMARY KEY NOT NULL,
    oldest_message_at TEXT
)";

/// Where the Beeper Client API answers, the token it takes, and how long
/// to wait while Beeper is still fetching a page from its servers.
#[derive(Debug, Clone)]
pub struct Api {
    pub base_url: String,
    pub token: String,
    pub retry_delay: Duration,
    client: reqwest::Client,
}

/// The desktop app's address: a constant in the app.
pub const DESKTOP_URL: &str = "http://127.0.0.1:23373";

/// How many times one page is asked for again while Beeper answers
/// `hasMore` with no cursor, which it does while it fetches that page.
const PAGE_RETRIES: u32 = 15;

/// One request waits at most this long. Beeper's bridge gives up on a
/// page it cannot fetch after 25 seconds.
const CALL_TIMEOUT: Duration = Duration::from_secs(120);

/// The most of an error's body a problem row quotes.
const ERROR_BODY_CHARS: usize = 300;

impl Api {
    pub fn new(base_url: &str, token: String) -> Result<Self> {
        // Only plain `http` to this machine is sent, but reqwest builds no
        // client without a TLS setup, and this is the tree's one.
        let client = reqwest::Client::builder()
            .tls_backend_preconfigured(datalib_fetch::tls_config())
            .timeout(CALL_TIMEOUT)
            .build()
            .context("build the HTTP client")?;
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            token,
            retry_delay: Duration::from_secs(2),
            client,
        })
    }

    async fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        let url = format!("{}{path}", self.base_url);
        let resp = self
            .client
            .get(&url)
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|e| {
                anyhow!(
                    "GET {url}: {e}; is Beeper running with Allow connections on, \
                     under Settings, Beeper Desktop API?"
                )
            })?;
        let status = resp.status();
        let body = resp
            .bytes()
            .await
            .with_context(|| format!("GET {url}: read the answer"))?;
        if status == reqwest::StatusCode::UNAUTHORIZED {
            bail!(
                "GET {url}: Beeper refused the token (401). Make a new one in Beeper, under \
                 Settings, Beeper Desktop API"
            );
        }
        if !status.is_success() {
            let said: String = String::from_utf8_lossy(&body)
                .chars()
                .take(ERROR_BODY_CHARS)
                .collect();
            bail!("GET {url}: {status}: {said}");
        }
        serde_json::from_slice(&body).with_context(|| format!("GET {url}: not the JSON expected"))
    }

    async fn messages(&self, room: &str, cursor: Option<&str>) -> Result<Page> {
        let mut path = format!("/v1/chats/{}/messages", urlencoding::encode(room));
        if let Some(cursor) = cursor {
            path.push_str(&format!(
                "?cursor={}&direction=before",
                urlencoding::encode(cursor)
            ));
        }
        self.get(&path).await
    }
}

/// The API this source's settings name, with the token from the
/// environment variable its `token_env_var` names.
pub fn api_for(sync: &BeeperSync, env: impl Fn(&str) -> Option<String>) -> Result<Api> {
    let var = sync
        .token_env_var
        .as_deref()
        .unwrap_or(datalib_env::BEEPER_API_TOKEN);
    let token = env(var)
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            anyhow!(
                "the environment variable `{var}` holds no token: fetching older messages needs \
                 a token for the Beeper Client API, made in Beeper under Settings, Beeper \
                 Desktop API, in a variable `texts.token_env_var` names (a step is handed \
                 only the variables its params name)"
            )
        })?;
    Api::new(sync.url.as_deref().unwrap_or(DESKTOP_URL), token)
}

/// One page of `GET /v1/chats/{chatID}/messages`: newest first, and only
/// what this pass reads of it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    #[serde(default)]
    pub items: Vec<Item>,
    #[serde(default)]
    pub has_more: bool,
    pub oldest_cursor: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Item {
    pub timestamp: String,
}

impl Page {
    /// The oldest message on the page: its time as Beeper wrote it, and
    /// in milliseconds.
    fn oldest(&self) -> Option<(i64, &str)> {
        self.items
            .iter()
            .filter_map(|i| {
                let ms = datalib_time::parse_strict(&i.timestamp)
                    .ok()?
                    .to_unix_millis();
                Some((ms, i.timestamp.as_str()))
            })
            .min_by_key(|(ms, _)| *ms)
    }
}

/// What to do after a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    /// Ask for the page before this cursor.
    Older(String),
    /// Ask for the same page again: Beeper is still fetching it.
    Again,
    /// Stop: the chat's first message is on this page.
    Start,
    /// Stop: this page reaches messages the store held before this run,
    /// in a chat whose start an earlier run reached.
    Held,
}

/// The step after `page`. `held_through` is the newest message the store
/// held before this run, in milliseconds, for a chat whose start an
/// earlier run reached; everything before it was fetched then.
pub fn next(page: &Page, held_through: Option<i64>) -> Next {
    if !page.has_more {
        return Next::Start;
    }
    if let (Some(held), Some((oldest, _))) = (held_through, page.oldest()) {
        if oldest <= held {
            return Next::Held;
        }
    }
    match &page.oldest_cursor {
        Some(cursor) => Next::Older(cursor.clone()),
        None => Next::Again,
    }
}

#[derive(Debug, Default)]
pub struct Summary {
    pub chats: usize,
    pub pages: usize,
    pub starts_reached: usize,
    pub failed: usize,
}

impl Summary {
    pub fn summary(&self) -> String {
        format!(
            "history: chats={} pages={} starts_reached={} failed={}",
            self.chats, self.pages, self.starts_reached, self.failed
        )
    }
}

/// How one chat's walk ended.
enum Walked {
    Ended {
        next: Next,
        pages: usize,
        oldest: Option<String>,
    },
    Stopped,
}

/// Page every chat of `index_db` back as far as it needs to go. A chat
/// whose start no run has reached goes to its start; one whose start was
/// reached goes back until it meets what the store held, so the messages
/// that arrived since are all fetched. Writes `beeper_history_starts`;
/// does not commit.
pub async fn fetch(
    index_db: &Path,
    db: &RawDb,
    api: &Api,
    progress: &Progress,
    found: &RunProblems,
    stop: &StopFlag,
) -> Result<Summary> {
    // Fails the whole pass, once, when Beeper is not answering or refuses
    // the token: every chat would fail the same way. Not `/v1/info`, which
    // Beeper answers without a token.
    let _: serde_json::Value = api.get("/v1/accounts").await?;

    let rooms = rooms(index_db).await?;
    let started = started_rooms(db).await?;
    let held = held_through(db).await?;
    let mut summary = Summary::default();
    for (i, room) in rooms.iter().enumerate() {
        if stop.requested() {
            return Ok(summary);
        }
        progress.set_message(&format!(
            "fetching older messages: chat {} of {}",
            i + 1,
            rooms.len()
        ));
        let held_through = started
            .contains(room)
            .then(|| held.get(room).copied())
            .flatten();
        match walk(api, room, held_through, stop).await {
            Ok(Walked::Stopped) => return Ok(summary),
            Ok(Walked::Ended {
                next,
                pages,
                oldest,
            }) => {
                summary.chats += 1;
                summary.pages += pages;
                if next == Next::Start && !started.contains(room) {
                    record_start(db, room, oldest.as_deref()).await?;
                    summary.starts_reached += 1;
                }
            }
            Err(e) => {
                summary.failed += 1;
                found.record_failed(HISTORY_STARTS, room, format!("{e:#}"));
            }
        }
    }
    found.records_tried_all(HISTORY_STARTS);
    Ok(summary)
}

async fn walk(api: &Api, room: &str, held_through: Option<i64>, stop: &StopFlag) -> Result<Walked> {
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    let mut retries = 0;
    let mut oldest: Option<(i64, String)> = None;
    loop {
        if stop.requested() {
            return Ok(Walked::Stopped);
        }
        let page = api.messages(room, cursor.as_deref()).await?;
        pages += 1;
        if let Some((ms, at)) = page.oldest() {
            if oldest.as_ref().is_none_or(|(o, _)| ms < *o) {
                oldest = Some((ms, at.to_string()));
            }
        }
        match next(&page, held_through) {
            Next::Older(c) => {
                cursor = Some(c);
                retries = 0;
            }
            Next::Again => {
                retries += 1;
                if retries > PAGE_RETRIES {
                    bail!("Beeper was still fetching a page after {PAGE_RETRIES} retries; the next sync goes on");
                }
                if stop.sleep_unless_stopped(api.retry_delay).await {
                    return Ok(Walked::Stopped);
                }
            }
            next @ (Next::Start | Next::Held) => {
                return Ok(Walked::Ended {
                    next,
                    pages,
                    oldest: oldest.map(|(_, at)| at),
                })
            }
        }
    }
}

/// The chats of `index.db` the API lists messages for: every one but
/// Beeper's own spaces and lists, whose accounts start with `$`.
async fn rooms(index_db: &Path) -> Result<Vec<String>> {
    let opts = datalib_sqlite_open::file(index_db)
        .read_only(true)
        .create_if_missing(false);
    let mut conn = SqliteConnection::connect_with(&opts)
        .await
        .with_context(|| format!("open {} read-only", index_db.display()))?;
    let rooms = sql!(
        "beeper.history_list_rooms",
        "SELECT threadID FROM threads
          WHERE accountID IS NOT NULL AND accountID NOT LIKE '$%'
          ORDER BY threadID"
    )
    .query_scalar()
    .fetch_all(&mut conn)
    .await
    .context("list the chats in index.db");
    let _ = conn.close().await;
    rooms
}

async fn started_rooms(db: &RawDb) -> Result<HashSet<String>> {
    let rooms: Vec<String> = sql!(
        "beeper.history_list_started",
        "SELECT room_id FROM beeper_history_starts"
    )
    .query_scalar()
    .fetch_all(db.pool())
    .await
    .context("read beeper_history_starts")?;
    Ok(rooms.into_iter().collect())
}

/// The newest message the store holds in each chat. The mirror makes
/// `mx_room_messages` on its first run, so a store that never mirrored
/// holds none.
async fn held_through(db: &RawDb) -> Result<HashMap<String, i64>> {
    let mirrored: bool = sql!(
        "beeper.history_mirrored_messages",
        "SELECT EXISTS (SELECT 1 FROM sqlite_master
                         WHERE type = 'table' AND name = 'mx_room_messages')"
    )
    .query_scalar()
    .fetch_one(db.pool())
    .await
    .context("look for mx_room_messages")?;
    if !mirrored {
        return Ok(HashMap::new());
    }
    let rows: Vec<(String, i64)> = sql!(
        "beeper.history_newest_held",
        "SELECT roomID, max(timestamp) FROM mx_room_messages
          WHERE timestamp IS NOT NULL GROUP BY roomID"
    )
    .query_as()
    .fetch_all(db.pool())
    .await
    .context("read the newest message held in each chat")?;
    Ok(rows.into_iter().collect())
}

async fn record_start(db: &RawDb, room: &str, oldest: Option<&str>) -> Result<()> {
    sql!(
        "beeper.history_insert_start",
        "INSERT OR IGNORE INTO beeper_history_starts (room_id, oldest_message_at) VALUES (?, ?)"
    )
    .query()
    .bind(room)
    .bind(oldest)
    .execute(db.pool())
    .await
    .context("insert beeper_history_starts")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(times: &[&str], has_more: bool, cursor: Option<&str>) -> Page {
        Page {
            items: times
                .iter()
                .map(|t| Item {
                    timestamp: t.to_string(),
                })
                .collect(),
            has_more,
            oldest_cursor: cursor.map(String::from),
        }
    }

    fn ms(t: &str) -> i64 {
        datalib_time::parse_strict(t).unwrap().to_unix_millis()
    }

    /// `hasMore: false` is the chat's start, held messages or not.
    #[test]
    fn a_page_with_nothing_older_is_the_start() {
        let p = page(&["2026-01-02T00:00:00Z"], false, None);
        assert_eq!(next(&p, None), Next::Start);
        assert_eq!(next(&p, Some(ms("2026-01-03T00:00:00Z"))), Next::Start);
    }

    /// Beeper answers `hasMore` with no cursor while it fetches the page
    /// from its servers; the same page is asked for again.
    #[test]
    fn more_with_no_cursor_asks_again() {
        assert_eq!(next(&page(&[], true, None), None), Next::Again);
    }

    /// A chat whose start no run reached goes on past what the store
    /// holds: the older part may never have been fetched.
    #[test]
    fn a_chat_not_yet_started_pages_past_what_is_held() {
        let p = page(&["2026-01-02T00:00:00Z"], true, Some("-17"));
        assert_eq!(next(&p, None), Next::Older("-17".to_string()));
    }

    /// A chat whose start was reached stops at the page that reaches the
    /// newest message held before this run, and not before it.
    #[test]
    fn a_started_chat_stops_where_the_store_holds() {
        let held = ms("2026-01-02T00:00:00Z");
        let newer = page(&["2026-01-03T00:00:00Z"], true, Some("9"));
        assert_eq!(next(&newer, Some(held)), Next::Older("9".to_string()));
        let reaching = page(
            &["2026-01-03T00:00:00Z", "2026-01-02T00:00:00Z"],
            true,
            Some("8"),
        );
        assert_eq!(next(&reaching, Some(held)), Next::Held);
    }

    /// The oldest message on a page decides, whatever order the page is in.
    #[test]
    fn the_oldest_message_is_read_from_the_whole_page() {
        let p = page(
            &[
                "2026-01-03T00:00:00Z",
                "2026-01-01T00:00:00Z",
                "2026-01-02T00:00:00Z",
            ],
            true,
            Some("1"),
        );
        assert_eq!(p.oldest().map(|(_, at)| at), Some("2026-01-01T00:00:00Z"));
    }
}
