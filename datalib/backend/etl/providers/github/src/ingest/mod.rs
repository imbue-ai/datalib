//! GitHub downloader: identity + every authored/commented/@mentioned PR
//! plus its comments + reviews. Writes a single doltlite database at
//! `<data_root>/<group>/ingest/entities.doltlite_db`; see [`db`] for the
//! schema and [`datalib_etl::doltlite_raw`] for the design rationale.
//! The run itself — the searches, what is owed, the fetch loop — is
//! `datalib_etl_forge_ingest_common`; this crate supplies the endpoints
//! and the tables.

pub mod db;
pub mod schema_raw;
pub mod uploads;

use std::collections::HashSet;
use std::time::Duration;

use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::Utc;
use datalib_etl::bulk::BulkUpsertable;
use datalib_etl::raw_store::Sealer;
use datalib_etl_forge_ingest_common::{
    get_change_request, media, sync, walk_children, Answer, Bounds, Forge, ForgeClient, ForgeError,
    Listed, Search, SyncOptions,
};
use datalib_etl_web::http::{
    default_retryability, parse_retry_after, HttpResponse, HttpService, LatchkeySettings,
    Retryability,
};
use datalib_time::IsoOffsetTimestamp;
use serde::Serialize;
use serde_json::{json, Value};
use sqlx::{Sqlite, SqlitePool, Transaction};

pub use datalib_etl_forge_ingest_common::PER_PAGE;
pub use db::{block_on_load_all, db_path_for, LoadedChild, LoadedPullRequest, LoadedRaw, RawDb};

use schema_raw::{pr_pk, GithubAttachmentRow, GithubRemoteMediaRow, PullRequestRow};

pub const BASE: &str = "https://api.github.com";

pub const ENTITY_SELF: &str = "self_identity";
pub const ENTITY_PR: &str = "pull_request";
pub const ENTITY_ISSUE_COMMENT: &str = "issue_comment";
pub const ENTITY_PR_REVIEW: &str = "pr_review";
pub const ENTITY_PR_REVIEW_COMMENT: &str = "pr_review_comment";

/// Default discovery scopes. `author:@me` and `commenter:@me` cover "PRs
/// I opened" and "PRs I commented on"; `mentions:@me` adds "PRs where
/// someone @-mentioned me" so the user gets notified of incoming review
/// pings even on PRs they otherwise wouldn't touch.
pub const DEFAULT_SCOPES: &[&str] = &["author:@me", "commenter:@me", "mentions:@me"];

#[derive(Debug, Clone)]
pub struct FetchOptions {
    /// Which latchkey identity the download authenticates as, from the
    /// source's `latchkey_settings:` block. Default = the only stored
    /// account for the service.
    pub latchkey: LatchkeySettings,
    /// The store this run writes into, opened and closed by the caller.
    /// A download never opens a store of its own: one writer per file
    /// (`datalib/backend/etl/README.md` § "One writer per file, by
    /// construction").
    pub db: RawDb,
    /// Discovery scopes (search-issues `is:pr <scope>` clauses).
    pub scopes: Vec<String>,
    /// On a store with data, search only for PRs updated in the last N
    /// days; 0 is unbounded. A first search has no floor.
    pub refresh_window_days: u32,
    /// Most PRs to fetch this run (`None` = unbounded); the rest stay
    /// owed to later runs.
    pub max_prs: Option<usize>,
    /// Explicit PR targets. When non-empty, discovery is skipped and
    /// only these PRs are fetched. Each entry is `(repo_full_name,
    /// pr_number)`; callers parse user-supplied refs (URL or
    /// `owner/repo#NUM`) via [`parse_pr_ref`] beforehand.
    pub targets: Vec<(String, u32)>,
    /// Search everything and fetch everything listed: a full backfill.
    pub full_sync: bool,
    pub sleep_between: Duration,
    pub progress: datalib_etl::progress::Progress,
    /// Cross-provider knobs (the checkpoint cadence, the stop flag).
    pub control: datalib_etl::control::DownloadControl,
    /// The run's pinned clock: the top of every search.
    pub now: IsoOffsetTimestamp,
    /// Seals as PRs land, when the step driver hands one over.
    pub sealer: Option<Sealer>,
}

impl FetchOptions {
    /// Every field defaulted except the store and the clock, which have
    /// none to give: a live handle the caller opens and closes, and the
    /// run's pinned now.
    pub fn new(db: RawDb, now: IsoOffsetTimestamp) -> Self {
        Self {
            latchkey: LatchkeySettings::default(),
            db,
            scopes: DEFAULT_SCOPES.iter().map(|s| s.to_string()).collect(),
            refresh_window_days: 30,
            max_prs: None,
            targets: Vec::new(),
            full_sync: false,
            sleep_between: Duration::ZERO,
            progress: datalib_etl::progress::Progress::noop(),
            control: datalib_etl::control::DownloadControl::default(),
            now,
            sealer: None,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, Serialize)]
pub struct FetchSummary {
    pub new_prs: usize,
    pub new_issue_comments: usize,
    pub new_reviews: usize,
    pub new_review_comments: usize,
    /// PRs the searches listed at the `updated_at` the store already
    /// holds them at: not fetched.
    pub unchanged_prs: usize,
    /// PR children GitHub no longer lists — deleted comments and reviews.
    pub pruned: usize,
    pub requests: u64,
}

/// How long to wait out a limit GitHub names no wait for. Its docs ask for
/// at least a minute.
const WAIT_OUT_A_LIMIT: Duration = Duration::from_secs(60);

/// GitHub's retry classifier. A rate limit is a `403` or a `429`, and the
/// status does not tell a limit from a refusal. In the order GitHub's docs
/// give: `retry-after` is the wait; otherwise `x-ratelimit-remaining: 0`
/// means wait for `x-ratelimit-reset`; otherwise a secondary limit, which
/// says so in its message, is at least a minute. The search API has a
/// limit of its own, 30 requests a minute, which a long search can reach.
fn github_retryability(resp: &HttpResponse) -> Retryability {
    if !matches!(resp.status, 403 | 429) {
        return default_retryability(resp);
    }
    if let Some(wait) = parse_retry_after(resp.header("retry-after")) {
        return Retryability::Retry {
            retry_after: Some(wait),
        };
    }
    if resp.header("x-ratelimit-remaining") == Some("0") {
        let retry_after = resp.header("x-ratelimit-reset").and_then(|reset| {
            reset.parse::<i64>().ok().map(|ts| {
                let now = chrono::Utc::now().timestamp();
                Duration::from_secs(((ts - now).max(0) as u64).saturating_add(1))
            })
        });
        return Retryability::Retry { retry_after };
    }
    let secondary = resp
        .body_str()
        .to_ascii_lowercase()
        .contains("secondary rate limit");
    if resp.status == 429 || secondary {
        return Retryability::Retry {
            retry_after: Some(WAIT_OUT_A_LIMIT),
        };
    }
    Retryability::Accept
}

/// A PR as fetched: its record and its three child lists, each whole.
pub struct PullRequest {
    payload: Value,
    children: Vec<(&'static Child, Vec<Value>)>,
}

struct Github<'a> {
    db: &'a RawDb,
    now: &'a IsoOffsetTimestamp,
}

#[async_trait]
impl Forge for Github<'_> {
    type Summary = FetchSummary;
    type Content = PullRequest;
    const ITEM: &'static str = "PR";
    const SIGIL: char = '#';
    const ITEM_TABLE: &'static str = PullRequestRow::TABLE;

    fn pool(&self) -> &SqlitePool {
        self.db.pool()
    }

    fn self_url(&self) -> String {
        format!("{BASE}/user")
    }

    async fn store_self(&self, me: &Value) -> Result<()> {
        self.db.upsert_self_identity(me, self.now).await
    }

    async fn search(
        &self,
        client: &ForgeClient,
        scope: &str,
        _me: &Value,
        bounds: &Bounds,
    ) -> Result<Search> {
        Ok(client.search(&search_url(scope, bounds)).await?)
    }

    fn listed(&self, item: &Value) -> Option<Listed> {
        let repo_url = item.get("repository_url")?.as_str()?;
        let repo = repo_url.rsplit("/repos/").next()?;
        let number = item.get("number").and_then(|v| v.as_u64()).unwrap_or(0);
        (!repo.is_empty() && number > 0 && repo.contains('/')).then(|| Listed {
            container: repo.to_string(),
            number: number as u32,
            updated_at: item
                .get("updated_at")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
        })
    }

    fn item_key(&self, container: &str, number: u32) -> String {
        pr_pk(container, number)
    }

    fn stamp(&self, at: &IsoOffsetTimestamp) -> String {
        stamp(at)
    }

    async fn any_stored(&self) -> Result<bool> {
        self.db.any_pull_requests().await
    }

    async fn fetch_one(
        &self,
        client: &ForgeClient,
        repo: &str,
        num: u32,
    ) -> Result<Answer<PullRequest>> {
        let pr_url = format!("{BASE}/repos/{repo}/pulls/{num}");
        let payload = match get_change_request(client, &pr_url).await? {
            Ok(v) => v,
            Err(miss) => return Ok(miss),
        };
        // Each of these endpoints returns the PR's *whole* child list, so
        // a child we hold that the list did not mention was deleted on
        // GitHub — a resolved review thread, a comment its author removed.
        let mut shortfalls = Vec::new();
        let mut children = Vec::with_capacity(CHILDREN.len());
        for child in &CHILDREN {
            let url = format!("{BASE}/repos/{repo}/{}", (child.path)(num));
            let listed = match walk_children(client, &url, child.what).await? {
                Ok(listed) => listed,
                Err(e) => {
                    shortfalls.push(e);
                    continue;
                }
            };
            let without_id = listed.iter().filter(|v| id_of(v).is_none()).count();
            if without_id > 0 {
                shortfalls.push(format!(
                    "{without_id} of its {} came back without an id",
                    child.what
                ));
                continue;
            }
            children.push((child, listed));
        }
        Ok(Answer::from_shortfalls(
            PullRequest { payload, children },
            shortfalls,
        ))
    }

    async fn store_one(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        repo: &str,
        num: u32,
        pr: &PullRequest,
        summary: &mut FetchSummary,
    ) -> Result<()> {
        self.db
            .store_pull_request(tx, repo, num, &pr.payload)
            .await?;
        summary.new_prs += 1;
        for (child, listed) in &pr.children {
            let keep: HashSet<String> = listed
                .iter()
                .filter_map(id_of)
                .map(|n| n.to_string())
                .collect();
            self.db
                .store_children(tx, child.table, repo, num, listed, self.now)
                .await?;
            *(child.count)(summary) += listed.len();
            summary.pruned += self
                .db
                .prune_pr_children(tx, child.table, child.by_pr, repo, num, &keep)
                .await?;
        }
        let records: Vec<Value> = std::iter::once(&pr.payload)
            .chain(pr.children.iter().flat_map(|(_, listed)| listed))
            .cloned()
            .collect();
        media::list::<GithubAttachmentRow, GithubRemoteMediaRow>(
            tx,
            &uploads::HOSTS,
            &pr_pk(repo, num),
            &records,
        )
        .await
    }

    fn record_unchanged(&self, summary: &mut FetchSummary, count: usize) {
        summary.unchanged_prs = count;
    }

    fn record_requests(&self, summary: &mut FetchSummary, requests: u64) {
        summary.requests = requests;
    }
}

fn id_of(v: &Value) -> Option<i64> {
    v.get("id").and_then(|i| i.as_i64())
}

/// One of a PR's child lists: where it is read, the table it lands in,
/// and the summary count it adds to.
struct Child {
    table: &'static str,
    /// The index on the table's `(repo_full_name, pr_number)`.
    by_pr: &'static str,
    what: &'static str,
    path: fn(u32) -> String,
    count: fn(&mut FetchSummary) -> &mut usize,
}

static CHILDREN: [Child; 3] = [
    Child {
        table: "issue_comments",
        by_pr: "issue_comments_by_pr",
        what: "issue comments",
        path: |num| format!("issues/{num}/comments?per_page={PER_PAGE}"),
        count: |s| &mut s.new_issue_comments,
    },
    Child {
        table: "pr_reviews",
        by_pr: "pr_reviews_by_pr",
        what: "reviews",
        path: |num| format!("pulls/{num}/reviews?per_page={PER_PAGE}"),
        count: |s| &mut s.new_reviews,
    },
    Child {
        table: "pr_review_comments",
        by_pr: "pr_review_comments_by_pr",
        what: "review comments",
        path: |num| format!("pulls/{num}/comments?per_page={PER_PAGE}"),
        count: |s| &mut s.new_review_comments,
    },
];

/// The search-issues request for one discovery scope, bounded by
/// `updated_at`. The top is the whole stamp, because a search cut off at
/// GitHub's cap carries on from its oldest result, and a date could not
/// get past a day with more results than one search answers. The bottom
/// is [`since_param`]'s date.
pub fn search_url(scope: &str, bounds: &Bounds) -> String {
    let mut q = format!("is:pr {scope}");
    match (&bounds.lo, &bounds.hi) {
        (Some(lo), Some(hi)) => q.push_str(&format!(" updated:{}..{hi}", since_param(lo))),
        (Some(lo), None) => q.push_str(&format!(" updated:>={}", since_param(lo))),
        (None, Some(hi)) => q.push_str(&format!(" updated:<={hi}")),
        (None, None) => {}
    }
    format!(
        "{BASE}/search/issues?q={}&per_page={PER_PAGE}&sort=updated&order=desc",
        urlencoding::encode(&q)
    )
}

/// Search takes a date, or a date and time. A bottom bound's 10-char prefix
/// is its date, which reaches down to the start of that day.
pub fn since_param(stamp: &str) -> String {
    stamp.get(..10).unwrap_or(stamp).to_string()
}

/// `at` as GitHub spells `updated_at`: UTC, to the second, `Z`.
pub fn stamp(at: &IsoOffsetTimestamp) -> String {
    at.inner()
        .with_timezone(&Utc)
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

pub async fn fetch(opts: FetchOptions) -> Result<FetchSummary> {
    let client = ForgeClient::new(
        HttpService::Github,
        github_retryability,
        opts.latchkey.clone(),
    );
    let run_config = json!({
        "scopes": opts.scopes,
        "refresh_window_days": opts.refresh_window_days,
        "max_prs": opts.max_prs,
        "targets": opts.targets,
        "full_sync": opts.full_sync,
    });
    sync(
        &Github {
            db: &opts.db,
            now: &opts.now,
        },
        &client,
        SyncOptions {
            scopes: &opts.scopes,
            refresh_window_days: opts.refresh_window_days,
            max_items: opts.max_prs,
            targets: &opts.targets,
            full_sync: opts.full_sync,
            now: &opts.now,
            stop: &opts.control.stop,
            sleep_between: opts.sleep_between,
            progress: &opts.progress,
            sealer: opts.sealer.as_ref(),
            run_config,
        },
    )
    .await
}

/// The client the uploads are found with: each body as HTML too.
pub fn uploads_client(latchkey: &LatchkeySettings) -> ForgeClient {
    ForgeClient::new(HttpService::Github, github_retryability, latchkey.clone())
        .accepting(uploads::FULL_JSON)
}

/// Who the credential signs in as: `/user`, the one request a run cannot
/// do without.
pub async fn signed_in_user(latchkey: &LatchkeySettings) -> Result<Value, ForgeError> {
    let client = ForgeClient::new(HttpService::Github, github_retryability, latchkey.clone());
    let (me, _) = client.get(&format!("{BASE}/user")).await?;
    Ok(me)
}

pub fn parse_pr_ref(s: &str) -> Result<(String, u32)> {
    // A link copied from a comment ends `#issuecomment-…`, so a URL is
    // recognized before `#` is read as the number's sigil.
    if let Some(rest) = s.strip_prefix("https://github.com/") {
        let path = rest.split(['#', '?']).next().unwrap_or(rest);
        let parts: Vec<&str> = path.split('/').collect();
        if parts.len() >= 4 && (parts[2] == "pull" || parts[2] == "pulls") {
            let repo = format!("{}/{}", parts[0], parts[1]);
            let n: u32 = parts[3].parse().context("bad PR number in URL")?;
            return Ok((repo, n));
        }
    } else if let Some((repo, num)) = s.split_once('#') {
        let n: u32 = num
            .parse()
            .with_context(|| format!("bad PR number {num:?}"))?;
        return Ok((repo.to_string(), n));
    }
    anyhow::bail!("expected owner/repo#NUM or a github.com PR URL, got {s:?}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pr_key_splits_back_into_repo_and_number() {
        assert_eq!(
            datalib_etl_forge_ingest_common::split_item_key(
                &pr_pk("o/r", 7),
                <Github<'_> as Forge>::SIGIL
            ),
            Some(("o/r".to_string(), 7))
        );
    }

    #[test]
    fn parse_pr_ref_accepts_hash_form_and_url() {
        let (r, n) = parse_pr_ref("imbue-ai/mngr#1650").unwrap();
        assert_eq!(r, "imbue-ai/mngr");
        assert_eq!(n, 1650);
        let (r, n) = parse_pr_ref("https://github.com/imbue-ai/mngr/pull/1650").unwrap();
        assert_eq!(r, "imbue-ai/mngr");
        assert_eq!(n, 1650);
    }

    fn answer(status: u16, headers: &[(&str, &str)], body: &str) -> HttpResponse {
        HttpResponse {
            status,
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body: body.as_bytes().to_vec(),
            duration_ms: 0,
        }
    }

    /// A limit is a wait whichever status it comes as, and the wait is the
    /// one GitHub names. A 403 that is no limit is a refusal, for the
    /// caller to report.
    #[test]
    fn a_limit_is_waited_out_and_a_refusal_is_not() {
        let waits = |r: &HttpResponse| match github_retryability(r) {
            Retryability::Retry {
                retry_after: Some(d),
            } => Some(d.as_secs()),
            Retryability::Retry { retry_after: None } => panic!("no wait named for {r:?}"),
            Retryability::RetryAfterUncapped(_) => panic!("an uncapped wait for {r:?}"),
            Retryability::Unexpected => panic!("a limit taken for a failure: {r:?}"),
            Retryability::Accept => None,
        };
        for status in [403, 429] {
            assert_eq!(
                waits(&answer(status, &[("retry-after", "7")], "")),
                Some(7),
                "{status}: retry-after is the wait"
            );
            assert_eq!(
                waits(&answer(
                    status,
                    &[("retry-after", "7"), ("x-ratelimit-remaining", "0")],
                    ""
                )),
                Some(7),
                "{status}: retry-after comes first"
            );
            let reset = (chrono::Utc::now().timestamp() + 1000).to_string();
            let until_reset = waits(&answer(
                status,
                &[
                    ("x-ratelimit-remaining", "0"),
                    ("x-ratelimit-reset", &reset),
                ],
                "",
            ))
            .unwrap();
            assert!(
                (900..=1001).contains(&until_reset),
                "{status}: {until_reset}"
            );
            assert_eq!(
                waits(&answer(
                    status,
                    &[("x-ratelimit-remaining", "11")],
                    r#"{"message":"You have exceeded a secondary rate limit."}"#
                )),
                Some(60),
                "{status}: a secondary limit names no wait: at least a minute"
            );
        }
        assert_eq!(waits(&answer(429, &[], "")), Some(60));
        assert_eq!(
            waits(&answer(
                403,
                &[("x-ratelimit-remaining", "11")],
                r#"{"message":"Resource not accessible by personal access token"}"#
            )),
            None,
            "a refusal"
        );
        assert_eq!(
            waits(&answer(503, &[("retry-after", "7")], "")),
            Some(7),
            "the rest is the shared classifier's"
        );
        assert_eq!(waits(&answer(200, &[("retry-after", "7")], "")), None);
    }

    /// The wizard says to paste a link, and a link copied from a browser
    /// can point inside the PR. Reading the fragment as the PR number
    /// failed the whole sync.
    #[test]
    fn a_pasted_link_may_point_inside_the_pr() {
        for link in [
            "https://github.com/enterprise/warp-core/pull/42#issuecomment-1701",
            "https://github.com/enterprise/warp-core/pull/42?notification_referrer_id=NT",
            "https://github.com/enterprise/warp-core/pull/42/files#diff-abc",
            "https://github.com/enterprise/warp-core/pull/42/",
        ] {
            assert_eq!(
                parse_pr_ref(link).unwrap(),
                ("enterprise/warp-core".to_string(), 42),
                "{link}"
            );
        }
        assert!(parse_pr_ref("https://github.com/enterprise/warp-core#42").is_err());
        assert!(parse_pr_ref("https://github.com/enterprise/warp-core/issues/42").is_err());
    }

    /// The bottom is a date and the top a whole stamp; the run's now is
    /// spelled as the search's `updated_at` so the two sort together. The
    /// forms were checked against GitHub's own answers: a range may mix
    /// them, and a stamp at the top includes that stamp.
    #[test]
    fn a_search_is_bounded_in_githubs_own_spelling() {
        let q = |b: Bounds| {
            let url = search_url("author:@me", &b);
            urlencoding::decode(url.split("q=").nth(1).unwrap().split('&').next().unwrap())
                .unwrap()
                .into_owned()
        };
        assert_eq!(q(Bounds::default()), "is:pr author:@me");
        let lo = "2369-04-12T00:00:00Z".to_string();
        let hi = "2369-04-15T00:00:00Z".to_string();
        assert_eq!(
            q(Bounds {
                lo: Some(lo.clone()),
                hi: None
            }),
            "is:pr author:@me updated:>=2369-04-12"
        );
        assert_eq!(
            q(Bounds {
                lo: None,
                hi: Some(hi.clone())
            }),
            "is:pr author:@me updated:<=2369-04-15T00:00:00Z"
        );
        assert_eq!(
            q(Bounds {
                lo: Some(lo),
                hi: Some(hi)
            }),
            "is:pr author:@me updated:2369-04-12..2369-04-15T00:00:00Z"
        );
        let at = datalib_time::parse_strict("2369-04-15T02:00:00+02:00").unwrap();
        assert_eq!(stamp(&at), "2369-04-15T00:00:00Z");
    }
}
