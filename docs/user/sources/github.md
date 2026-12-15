# GitHub (`github`)

## GitHub

`type = "github"` — web API through latchkey (`api`). Mirrors pull
requests and their review threads.

The app's Add Data Source wizard has a form for it, or sign in from a
terminal. GitHub is built into latchkey; the browser flow creates a
personal access token during login:

```sh
latchkey auth browser github
```

That token can change and delete things as well as read them, and it
expires after 30 days, when you sign in again. For a narrower one, make
a token at <https://github.com/settings/tokens> and paste it into the
wizard's **Paste a key**: a classic token with the `repo` scope, or a
fine-grained one with read access to pull requests on the repositories
you want. In a terminal that is:

```sh
latchkey auth set github -H "Authorization: Bearer $(pbpaste)"
```

### Limitations

- **Only pull requests are mirrored, and only the ones GitHub's search finds under three filters: ones you opened (`author:@me`), ones you commented on (`commenter:@me`), and ones that mention you (`mentions:@me`).** Datalib does not run other searches, such as a review requested from you, an assignment, or a review you submitted. A pull request that matches only one of those is not in the copy. Plain issues, GitHub Discussions and repositories you never touched are never read. The cause is Datalib's own implementation: the three searches are fixed in the code. No option changes them. The one way to add other pull requests is `api.pull_requests`, which names pull requests one by one. While that list is set, nothing is searched.
- **Only github.com is reached.** GitHub Enterprise Server is not supported. The cause is Datalib's own implementation: the API address `https://api.github.com` is fixed in the code. Nothing can change it.
- **There is no `since`: the whole history is mirrored.** The first sync lists every matching pull request back to the start of the account and fetches each one. The cause is Datalib's own implementation: the source has no date option. `api.max_prs` (no cap unless set) spreads the first fetch over several runs. It does not narrow what is mirrored.
- **A first sync of a large account takes hours.** Pull requests are fetched one at a time. Each one costs at least four requests: the pull request, then its issue comments, its reviews and its review comments, 100 to a page. GitHub allows 5,000 requests an hour, so this is at most about 1,250 pull requests an hour. Searches have a separate limit of 30 requests a minute. When GitHub says a limit is reached, the download waits for as long as GitHub says, or a minute. The cause is the service's API (its rate limits) and Datalib's implementation (one request at a time). `common.download_params` decides when the download gives up waiting. It does not make the sync faster. The store can be read from the first checkpoint, and each pull request is either stored whole or not at all.
- **An edit or a new comment is seen only when GitHub moves the pull request's `updated_at`.** Each later sync searches only for pull requests updated since the last search. It fetches a pull request again only when the search reports a newer `updated_at` than the stored copy has. When it does, the pull request and all its comments and reviews are fetched again. The cause is Datalib's own implementation, which trusts GitHub's `updated_at`. In a measurement on a real account, no comment, review or review comment was newer than the `updated_at` the search reported. Nothing changes this.
- **A deleted comment or review may stay in the copy for a long time.** A comment, review or review comment is removed from the copy when a fresh fetch of its pull request no longer lists it. That fetch happens only when the pull request's `updated_at` moves (see above). Whether deleting a comment moves `updated_at` has not been measured. The cause is Datalib's own implementation. `when_deleted_upstream` is not offered.
- **A pull request that GitHub no longer serves is kept as it was last fetched.** This happens when GitHub answers 404 or 410, for example because the repository was deleted or the token lost access. The pull request leaves the list of pull requests to fetch, and no later sync asks for it again. Its copy stays, and is rendered and searched like any other. The cause is Datalib's own implementation. Nothing changes it.
- **Pull requests named in `api.pull_requests` are fetched on every run, whatever the store holds.** While the list is set, no search runs, so pull requests found earlier are not refreshed. A pull request that an earlier run could not fetch whole waits for the next run with an empty list. The cause is Datalib's own implementation.
- **The copy holds the conversation, not the code.** It keeps each pull request's record as `GET /repos/{repo}/pulls/{n}` returns it (title, body, state, branches, head and base commits, labels, requested reviewers) and its three comment lists. It does not keep the diff, the changed files, the commits, CI checks or statuses. An image uploaded to GitHub in a description or comment is downloaded with the pull request; an image on another host is downloaded only once you let it load in the app; any other attached file is not downloaded, and the text keeps its link. The rendered document does not show reactions or labels. The cause is Datalib's own implementation. Nothing changes it.
- **When a search answers more results than it can return, part of a scope may never be listed.** GitHub's search returns at most 1,000 results. The download then searches again below the oldest result, until the scope is covered. That cannot get past more than 1,000 pull requests that share one `updated_at` to the second. Those are left unlisted, a `listing:search <scope>` warning says so, and each run tries again. The cause is the service's API (the search's 1,000-result cap).
- **A search that GitHub answers with `incomplete_results` counts as not done.** Whatever it listed is kept, and the next run searches the same stretch again. A `listing:search <scope>` row says so. The cause is the service's API.

### Reading the copy

One rendered document per pull request, holding its description, reviews, general comments and inline review comments. The pull request's own node has `kind = "GitHub PR"` and carries the description. Each comment is a node of its own: `"GitHub Review"` for a review, `"GitHub PR Comment"` for a comment in the pull request's conversation, and `"GitHub Review Comment"` for an inline comment on the diff. Every node of one pull request shares its `document_uuid`, and the pull request sits under its repository, a node of kind `GitHub Repository` that `project:` finds by its full name. Nothing is rendered as a time series or as occurrences.

The raw store is `<data_root>/<source id>/ingest/entities.doltlite_db`. `pull_requests` holds one row per pull request. Its comments are in `issue_comments`, `pr_reviews` and `pr_review_comments`, each joined to it on `(repo_full_name, pr_number)`.

To tell "you" from others, use the `account` row. Its payload's `login` is the account that synced, and each comment's `user_login` is its author. A review comment's `pull_request_review_id` and `in_reply_to_id` are text, like every table's `id`, so they compare with it as they are.

## The raw store

GitHub's objects are kept as its REST API returned them, unchanged. Each table's `payload` is one object from one endpoint:

- `account`: from `GET /user`;
- `pull_requests`: from `GET /repos/{repo}/pulls/{n}`;
- `issue_comments`: from `GET /repos/{repo}/issues/{n}/comments`;
- `pr_reviews`: from `GET /repos/{repo}/pulls/{n}/reviews`;
- `pr_review_comments`: from `GET /repos/{repo}/pulls/{n}/comments`.

No field is set aside in `volatile_payload`.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a repository `owner/name` | `repo_full_name` on every table but `account` |
| a pull request's number | `pr_number`; the `pull_requests.id` is `<owner>/<name>#<number>` |
| a pull request's own numeric id | `json_extract(payload, '$.id')` on `pull_requests` |
| an issue comment's id (`#issuecomment-<id>` in a link) | `issue_comments.id`, as text |
| a review's id (`#pullrequestreview-<id>`) | `pr_reviews.id`; `pr_review_comments.pull_request_review_id` |
| a review comment's id (`#discussion_r<id>`) | `pr_review_comments.id`; `in_reply_to_id` on the replies to it |
| a user's login | `json_extract(payload, '$.login')` on `account`; `user_login` on comments and reviews; `json_extract(payload, '$.user.login')` on `pull_requests` |

**Who "me" is.** `account` is the account the source signs in as.

```sql
-- Pull requests I opened.
SELECT p.id, p.state, json_extract(p.payload, '$.title') AS title
  FROM pull_requests p, account a
 WHERE json_extract(p.payload, '$.user.login') = json_extract(a.payload, '$.login');
```

**One pull request's whole conversation, in time order:**

```sql
SELECT 'review' AS what, id, user_login, submitted_at AS at, state,
       json_extract(payload, '$.body') AS body
  FROM pr_reviews WHERE repo_full_name = :repo AND pr_number = :n
UNION ALL
SELECT 'comment', id, user_login, created_at, NULL,
       json_extract(payload, '$.body')
  FROM issue_comments WHERE repo_full_name = :repo AND pr_number = :n
UNION ALL
SELECT 'inline', id, user_login, created_at, NULL,
       json_extract(payload, '$.body')
  FROM pr_review_comments WHERE repo_full_name = :repo AND pr_number = :n
ORDER BY at;
```

**Inline threads.** A thread's first comment has `in_reply_to_id` NULL. Each reply's `in_reply_to_id` is the first comment's id:

```sql
SELECT r.id AS root, c.id, c.user_login, c.path, c.line, c.created_at
  FROM pr_review_comments r
  JOIN pr_review_comments c
    ON c.id = r.id OR c.in_reply_to_id = r.id
 WHERE r.in_reply_to_id IS NULL
   AND r.repo_full_name = :repo AND r.pr_number = :n
 ORDER BY r.id, c.created_at;
```

**A pull request GitHub no longer serves.** When GitHub answers 404 or 410 for a pull request, the stored copy is kept, and its row in `pull_requests_bookkeeping` and in `listed_change_requests` are removed. These queries find such pull requests:

```sql
SELECT p.id FROM pull_requests p
  LEFT JOIN pull_requests_bookkeeping b ON b.id = p.id
 WHERE b.id IS NULL;
```

**What has been looked at.** The download lists pull requests with GitHub's search, then fetches the ones it does not hold:

- `listed_change_requests` is every pull request a search has named, its `version` the newest `updated_at` any search gave it.
- `coverage` records the stretch of `updated_at` each search has looked at.
- A pull request is held at a version when its `pull_requests_bookkeeping.held_version` equals the listed `version`. The query is in the section "Is the copy complete?".

### Is the copy complete?

**1. What the download could not do.** These are the rows that mean something is missing:

```sql
SELECT scope_key, severity, reason, sample FROM problems
 WHERE scope_key LIKE 'pull_requests:%'   -- one pull request did not fetch whole
    OR scope_key LIKE 'listing:search %'  -- a search failed, was refused, or was cut off
    OR scope_key LIKE 'phase:%';          -- the run stopped early (phase:search, phase:fetch)
```

- `pull_requests:<owner>/<name>#<n>` means a fetch of that pull request, or of one of its comment lists, failed. It is an `error` when no copy is stored, and a `warning` when an older copy is stored and is now out of date. The next run tries again.
- `listing:search <filter>` has these meanings:
  - `error`: the search failed, and that stretch is still to search.
  - `warning` with reason `forbidden`: GitHub refused the token (401 or 403).
  - `warning` with reason `fetch_failed`: the search reached GitHub's 1,000-result cap and could not get past it.
- `phase:search` and `phase:fetch` mean the download gave up after rate limits or failures past its budget, or after 25 failed pull requests in a row. A row stays until a later run gets through.

**2. What is still owed.** A pull request is owed when a search listed it at an `updated_at` that its stored copy does not have:

```sql
SELECT l.id, l.version, b.held_version, b.attempt_count, b.last_error
  FROM listed_change_requests l
  LEFT JOIN pull_requests_bookkeeping b ON b.id = l.id
 WHERE b.fetched_at_utc IS NULL
    OR b.held_version IS NOT l.version;
```

An empty result means every pull request the searches have listed is held whole at the version listed. This is expected to be non-empty after a run capped by `max_prs`: the rest waits for later runs, and no `problems` row says so.

**3. Whether every search is caught up.** Each of the three filters should have exactly one `coverage` row, with `lo` empty:

```sql
SELECT scope, count(*) AS spans, min(lo) AS lo, max(hi) AS hi
  FROM coverage GROUP BY scope;
```

More than one span, or a non-empty `lo`, is a stretch still to search. A missing filter has never been searched. `hi` is when the last search of that filter began.

The newest `sync_runs` row's `status` says how the last run ended. It is `partial` when a search or the fetch loop ended early. A run with `api.pull_requests` set searches nothing, so neither query above covers the pull requests it names.

### `account`

`id` is the account's numeric user id, as text; `payload` is GitHub's
`GET /user` answer.

### `pull_requests`

One row per pull request the download has fetched.

| column | what it holds |
|---|---|
| `id` | `<owner>/<name>#<number>` |
| `payload` | GitHub's `GET /repos/{repo}/pulls/{n}` answer |
| `repo_full_name` | the repository, `<owner>/<name>`, as it was named when the pull request was listed |
| `pr_number` | the pull request's number in that repository |
| `state` | `open` or `closed`; a merged pull request is `closed` with `merged_at` set |
| `html_url` | the pull request's page on github.com |
| `head_sha` | the commit its branch points at (`head.sha`) |
| `base_sha` | the commit of the branch it merges into (`base.sha`) |
| `head_ref` | its branch's name (`head.ref`) |
| `base_ref` | the name of the branch it merges into (`base.ref`) |
| `updated_at` | when GitHub last saw it change, as GitHub writes it (`2369-04-12T08:15:00Z`) |
| `merged_at` | when it was merged; NULL if it was not |

### `issue_comments`

One row per comment in a pull request's conversation tab: the comments that are not on the diff.

| column | what it holds |
|---|---|
| `id` | GitHub's numeric id for the comment, as text |
| `payload` | the comment as `GET /repos/{repo}/issues/{n}/comments` lists it |
| `repo_full_name` | the repository of the pull request it is on |
| `pr_number` | the number of the pull request it is on |
| `html_url` | the comment's link (`…#issuecomment-<id>`) |
| `user_login` | its author's login |
| `created_at` | when it was written |
| `updated_at` | when it was last edited; equal to `created_at` if it never was |

### `pr_reviews`

One row per review: an approval, a request for changes, or a review that only comments. The review's inline comments are in `pr_review_comments`.

| column | what it holds |
|---|---|
| `id` | GitHub's numeric id for the review, as text |
| `payload` | the review as `GET /repos/{repo}/pulls/{n}/reviews` lists it |
| `repo_full_name` | the repository of the pull request it is on |
| `pr_number` | the number of the pull request it is on |
| `state` | GitHub's review state: `APPROVED`, `CHANGES_REQUESTED`, `COMMENTED`, `DISMISSED` or `PENDING` |
| `commit_id` | the commit that was reviewed |
| `user_login` | the reviewer's login |
| `submitted_at` | when it was submitted; a review has no `updated_at` |
| `html_url` | the review's link (`…#pullrequestreview-<id>`) |

### `pr_review_comments`

One row per inline comment on a pull request's diff, a reply in a thread included.

| column | what it holds |
|---|---|
| `id` | GitHub's numeric id for the comment, as text |
| `payload` | the comment as `GET /repos/{repo}/pulls/{n}/comments` lists it |
| `repo_full_name` | the repository of the pull request it is on |
| `pr_number` | the number of the pull request it is on |
| `in_reply_to_id` | for a reply, the id of the thread's first comment; NULL for the first comment |
| `pull_request_review_id` | the id of the review it was submitted with |
| `html_url` | the comment's link (`…#discussion_r<id>`) |
| `user_login` | its author's login |
| `path` | the file it is on |
| `line` | the line it is on in the current diff; NULL when that line is no longer in the diff |
| `original_line` | the line it was written on |
| `commit_id` | the commit the current position is on |
| `original_commit_id` | the commit it was written on |
| `created_at` | when it was written |
| `updated_at` | when it was last edited; equal to `created_at` if it never was |

### `github_attachments`

Each image uploaded to the pull request's bodies (its description, its comments, its reviews and its review comments; GitHub names one under `github.com/user-attachments/assets/`), and its copy in
`blobs.sqlite`. The download fetches every one it does not hold, as the
source's own file, with no one letting it load: GitHub's API answers the same bodies as HTML, which names a signed copy of each upload, and that copy is fetched by its URL alone.

| column | what it holds |
|---|---|
| `id` | `<pull request key>#<url>` |
| `owner_id` | the pull request whose description or comment shows it, keyed as `pull_requests.id` is |
| `name` | the upload's address as the body names it, made absolute |
| `blake3` | the `cas_objects.blake3` holding the copy; NULL until a run fetches it. A row the bodies no longer name is removed when the pull request is stored again |

### `github_remote_media`

Each image the pull request's bodies load from another host, and its copy in
`blobs.sqlite` once a person let it load. An image nobody let load stays
here without bytes and is never fetched.

| column | what it holds |
|---|---|
| `id` | `<pull request key>#<url>` |
| `owner_id` | the pull request that loads it, keyed as `pull_requests.id` is |
| `name` | the URL as it is fetched: absolute, its `&amp;`-style references decoded, its `#fragment` gone |
| `blake3` | the `cas_objects.blake3` holding the copy; NULL until a person lets it load and a run fetches it |

### `listed_change_requests`

One row per pull request a search has named. Nothing was fetched to make it: it is what the search said. A row is removed when GitHub answers 404 or 410 for the pull request.

| column | what it holds |
|---|---|
| `id` | the pull request, keyed as `pull_requests.id` is |
| `version` | the newest `updated_at` any search gave it; NULL when no search gave one |

### `coverage`

The stretches of `updated_at` each search has looked at whole. Every pull request the search returned in such a stretch is in `listed_change_requests`.

| column | what it holds |
|---|---|
| `scope` | `search:<filter>`: `search:author:@me`, `search:commenter:@me` or `search:mentions:@me` |
| `lo` | the oldest `updated_at` of the stretch, as GitHub writes it; empty for the start of time |
| `hi` | the newest `updated_at` of the stretch: the time the sync that covered it began, or a later result's `updated_at` if GitHub's clock was ahead |
