# GitHub: download

The ingest step of a `github` source mirrors GitHub pull requests and
their conversation from `api.github.com` into one doltlite raw store,
`<data_root>/<source_id>/ingest/entities.doltlite_db`. Every table keeps GitHub's payload untouched; the schema is in
`src/ingest/schema_raw.rs`.

| table | endpoint |
|---|---|
| `account` | `/user` |
| `pull_requests` | `/repos/{repo}/pulls/{n}` |
| `issue_comments` | `/repos/{repo}/issues/{n}/comments` |
| `pr_reviews` | `/repos/{repo}/pulls/{n}/reviews` |
| `pr_review_comments` | `/repos/{repo}/pulls/{n}/comments` |
| `listed_change_requests` | every PR a search named, its `version` the `updated_at` it gave |
| `coverage` | the stretch of `updated_at` each search scope has looked at |
| `github_attachments` | each image uploaded to a PR's bodies, and its copy in `blobs.sqlite` |
| `github_remote_media` | each image a PR's bodies load from another host |

The sync (the searches, what is owed, the fetch loop, child pruning,
what a failure costs) is shared with GitLab in
`datalib/backend/etl/forge-ingest-common/`; this crate supplies the
endpoints.

## Auth

One latchkey service: `github` (Bearer token, e.g. a fine-grained PAT
with read access to pull requests on the target repos). Latchkey injects
the `Authorization` header; this crate doesn't touch credentials.

The wizard's connection check is `datalib-step probe github`: one
`GET /user`, which names the account by its name and login and stores
nothing (`src/probe.rs`).

## Discovery scopes

Each scope in `DEFAULT_SCOPES` (`author:@me`, `commenter:@me`,
`mentions:@me`; a config cannot change them) goes through the
search-issues API as `is:pr <scope>`, bounded by
`updated:` to the stretch that scope has not looked at yet. The union
of the results is what is listed. `mentions:@me` is the cheap way to
catch incoming review pings on PRs the user otherwise wouldn't touch.

## What is owed

Three facts are stored, and what to fetch is worked out from them each
run ([`data_architecture_ingestion.md`](/docs/dev/data_architecture_ingestion.md#what-is-left-to-fetch-listed-minus-held)):

- **Listed.** Every search result is a row of `listed_change_requests`:
  the PR's key (`<owner>/<repo>#<n>`) and, as its `version`, the
  `updated_at` the search gave. A PR listed again keeps the newest stamp any search gave it. A
  row goes only when GitHub says the PR is gone.

  The search's `updated_at` is trusted to move whenever anything under
  the PR does. Measured against a live account: across 14 PRs with
  issue comments, reviews and review comments, no comment, review or
  review comment (by its `created_at`, `updated_at` or `submitted_at`)
  was newer than the `updated_at` the search gave, and in 30 more the
  search's stamp equalled `GET /pulls/{n}`'s. A deleted child cannot
  be measured that way.
- **Looked at.** A search covers a span of `updated_at` in `coverage`
  (scope `search:<scope>`), written in the transaction that stores its
  results. The first search of a scope has no floor and covers from the
  beginning of time up to the run's clock (or the newest result, when
  GitHub's clock is ahead). A later run wants
  `[now − refresh_window_days, now]` — unbounded below when the window
  is 0 — and searches only the gaps between that and what is covered:
  normally one, above the last search's top, open-ended so a PR
  updated after the run began is listed too. Widening the window opens
  a gap below; nothing else remembers the config.
- **Held.** A PR's `pull_requests_bookkeeping.held_version` is the
  `updated_at` it was fetched for, written in the one transaction with
  its record, its three child lists, and the deletion of the stored
  children those lists no longer name (a removed comment, a resolved
  review thread).

A PR is owed when it is listed at a stamp its sidecar does not hold.
The ones never fetched go first, then the ones held at an older stamp;
within each, fewest attempts first, then by key. `max_prs` takes the first N of one run;
the rest stay owed, with no row saying so. Each PR is a transaction of
its own, sealed on the step's cadence, so a run that dies at any
request leaves a store the next run finishes
(`tests/github_tests/interrupt.rs` cuts a run at every request and
checks that). A seal holds each PR whole or not at all, so render starts
on the first seal and runs again on each later one, writing only the
documents that seal changed (`tests/github_tests/streaming.rs`). Each
render run still reads the whole store to find them, which is under two
seconds at 1,500 PRs.

GitHub's search answers at most 1000 results, newest first, and a search
is 30 requests a minute of its own limit, one per page of 100. A search
cut off there covers down to the oldest result it gave, and carries on
in the same run with a search below it (`updated:<=` that result's
whole stamp, so it is asked for again in case others share its stamp),
until the scope is covered, a search fails, or a stop is asked for. Each
search is stored as it lands, so a run stopped between two of them
keeps its place, and the next run searches only what is below. A search
that carried on leaves no row. One that gets no further, because as
many results share one `updated_at` as one search answers, ends with a
`listing:search <scope>` warning saying what is not listed, and each run
asks again. A search GitHub reports as `incomplete_results` covers
nothing, so the next run asks again.

`FetchOptions::full_sync`, which only tests set, searches every scope
with no bound and fetches everything listed, whatever the store holds.

A store written before the listing existed is carried over on open
(rung 1 of `schema_raw::LADDER`): every stored PR is listed at the
`updated_at` its record carries and held at it when its last fetch
landed whole, each scope's cursor becomes the top of a span from the
beginning of time, and the warning rows a cap wrote go.

## Images in a pull request's bodies

Each time a PR is stored, every image its description, comments,
reviews and review comments load is listed, owned by the PR
(`datalib_etl_forge_ingest_common::media`). One uploaded to GitHub, an
address under `github.com/user-attachments/assets/` (an older one
under `github.com/<repo>/assets/` or on `user-images.githubusercontent.com`),
goes on `github_attachments`; any other is remote media, on
`github_remote_media`, fetched only once a person lets it load
(`datalib/backend/etl/README.md` §"A document's remote media"). Rung 2
of the ladder lists them for the PRs a store already holds.

After the PRs, the download fetches every upload it does not hold, with
no allow row (`src/ingest/uploads.rs`). latchkey signs no request to
`github.com`, and a private repository's upload answers only a
signed-in browser, so each is fetched as GitHub's own pages fetch it:
the PR's bodies are read again with
`Accept: application/vnd.github.full+json`, whose `body_html` names a
copy of each upload on `private-user-images.githubusercontent.com`, by
the same uuid, with a token in its URL good for five minutes. That copy
is fetched by `datalib_remote_fetch` with nothing but its URL, and only
an image, audio or video is kept. What was read is used for four
minutes, then read again.

## When part of a sync fails

Only `/user` failing fails the step (without the account there is
nothing to search for — a credential GitHub refuses fails here), or a
read or write of the store. Anything else that fails is a `problems`
row, and the sync goes on with the rest.

- **A rate limit** is waited out, not read as a failure: the `403` or
  `429` of either the primary or the secondary limit, for as long as
  `retry-after` or `x-ratelimit-reset` says, or a minute when neither
  does. A `403` that is no limit is a refusal.
- **The shared retry loop giving up** (rate limits or failures past
  the source's budget) stops the requests there, rather than failing
  every PR after it; the run keeps what it fetched. A `phase:fetch`
  row (`phase:search` when it was a search) says so, and the step ends
  `incomplete`, not `succeeded`. What the searches listed stays owed,
  and the next run fetches the rest; the row goes with it.
- **A search** that fails is a `listing:search <scope>` row — a
  warning when GitHub refused the credential (401/403), an error
  otherwise. It covers nothing, so the next run searches the same
  stretch again. A discovery run that gets to its end replaces the
  last run's rows, so the next run whose searches all answer clears
  them; one that gave up adds its rows and clears none.
- **A PR** that could not be fetched whole — its own record, or one of
  its comment or review lists — stores nothing of that fetch and stays
  owed, with a row on it (`pull_requests:<owner>/<repo>#<n>`): an
  error when no copy of the PR is stored, a warning when one is and is
  now stale. The next run fetches it again, whether or not a search
  names it, and its next whole fetch clears the row. Twenty-five
  failures in a row end the run's fetching, as a `phase:fetch` row.
- **A PR GitHub answers 404 or 410 for** — its repository deleted, or
  out of this credential's reach — is gone, not failing: it leaves the
  listing, its row goes, and no later run asks for it again. A copy
  the store holds is kept, as the last one there was.

A run that was stopped records none of this: once a stop is asked
for, every request fails at once, and that says nothing about GitHub.
What it listed before the stop is stored, and the next run fetches it.

## Named pull requests

`api.pull_requests` (`owner/repo#NUM` or a github.com PR URL, one per
entry) skips discovery entirely, fetching just those PRs whatever the
store holds: nothing is listed or covered, and
a PR an earlier run could not fetch whole waits for the next discovery
run. A give-up of the retry loop is a `phase:fetch` row.

## Config

The `api` block of a `github` source (`github_config`):
`refresh_window_days`, `max_prs` (a per-run cap; see above), `pull_requests`.
`latchkey_settings` picks which stored account to use.

## Run it

Outside a sync, run `datalib-step run ingest github` by hand with the
step's params as JSON in `DATALIB_DAG_PARAMS`, such as
`{"api": {"pull_requests": ["<owner>/<repo>#<num>"]}}`
([`first_time_dev.md`](/docs/dev/first_time_dev.md) §"One source's
download, with no config").
