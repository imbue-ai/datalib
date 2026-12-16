# GitLab (`gitlab`)

## GitLab

`type = "gitlab"` — web API through latchkey (`api`). Mirrors merge
requests and their discussions.

GitLab is built into latchkey too, but takes a personal access token
you create yourself (User settings → Access tokens, with API read
access):

```sh
latchkey auth set gitlab -H "PRIVATE-TOKEN: $(pbpaste)"
```

An empty `api` table mirrors every merge request you opened, are
assigned or are a reviewer on. `api.merge_requests` (empty unless set)
names merge requests instead, each as `namespace/project!IID` or a
`https://gitlab.com/<project>/-/merge_requests/<iid>` URL; while it is
set, only those are fetched, on every run, whatever the store holds.
`api.max_mrs` (no cap unless set) fetches at most that many merge
requests a run and leaves the rest for the next.
`api.refresh_window_days` (unset or `0`: no limit) is how many days
back each run's lists must have looked; a run lists only the stretch no
earlier list covered.

### Limitations

- **Only merge requests are mirrored, and only the ones you created, are assigned to, or are a reviewer on.** GitLab's merge request list can only filter by author, assignee and reviewer. Datalib runs one list for each of these three. It does not read your to-do items (`/todos?action=mentioned`). A merge request where you only commented or were @mentioned is therefore not in the copy. Issues, epics, snippets and wiki pages are never read. The cause is the service's API (GitLab has no "commented by" or "mentions" filter on `GET /merge_requests`) and Datalib's own implementation (the three lists are fixed in the code). No option changes them. The one way to add other merge requests is `api.merge_requests`. While that list is set, no list is run, so merge requests found earlier are not refreshed.
- **Only gitlab.com is reached; a self-managed GitLab is not supported.** The cause is Datalib's own implementation. The API address `https://gitlab.com/api/v4` is fixed in the code, and a merge request whose address is not on `https://gitlab.com/` is ignored. Nothing can change it.
- **There is no `since`: the whole history is mirrored.** The first sync lists every matching merge request back to the start of the account and fetches each one. The cause is Datalib's own implementation: the source has no date option. `api.max_mrs` (no cap unless set) spreads the first fetch over several runs. It does not narrow what is mirrored.
- **Merge requests are fetched one at a time, two requests each.** Each merge request costs one request for its record and one per 100 of its discussions. A large first sync therefore takes a while. When GitLab answers 429 (rate limited), 502, 503 or 504, the download waits for as long as GitLab's `Retry-After` header says, or backs off on its own when there is none. A 500 is sent up to twice more; a 501 is not sent again. The cause is Datalib's own implementation (one request at a time) and the service's rate limits. `common.download_params` decides when the download gives up waiting.
- **An edit or a new comment is seen only when GitLab moves the merge request's `updated_at`.** Each later sync lists only merge requests updated since the last list. It fetches a merge request again only when the list reports a newer `updated_at` than the stored copy has. When it does, the merge request and all its discussions are fetched again. The cause is Datalib's own implementation, which trusts GitLab's `updated_at`. No one has measured which GitLab actions move it. Nothing changes this.
- **A deleted comment or thread is removed only on the next fetch of its merge request.** The copy drops a discussion that a fresh fetch no longer lists, and a deleted note leaves its discussion's stored copy. Both happen only when the merge request is fetched again (see above). The cause is Datalib's own implementation. `when_deleted_upstream` is not offered.
- **A merge request that GitLab no longer serves is kept as it was last fetched.** This happens when GitLab answers 404 or 410, for example because the project was deleted or the token lost access. The merge request leaves the list of merge requests to fetch, and no later sync asks for it again. The cause is Datalib's own implementation.
- **GitLab's system notes are stored but not rendered.** These include approvals, pushed commits, label and draft changes, and "resolved" events. The raw store keeps every note GitLab returns. The rendered document leaves out every note GitLab marks `system`, so an approval does not show there. The cause is Datalib's own implementation (a deliberate choice: those notes are GitLab's audit log). To see them, read the raw store.
- **The copy holds the conversation, not the code.** It keeps each merge request's record as `GET /projects/{id}/merge_requests/{iid}` returns it and its discussions. It does not keep the diff, the changed files, the commits, pipelines or the approval state. An image, audio or video file uploaded to GitLab in a description or note is downloaded with the merge request; an image on another host is downloaded only once you let it load in the app; any other uploaded file is not downloaded, and the text keeps its link. Unsubmitted draft review comments are not read. The cause is Datalib's own implementation (besides the uploads, only those two endpoints are read). Nothing changes it.
- **Avatar links are not stored exactly as sent.** A numeric `v=` parameter is removed from every `avatar_url`, so that a changed avatar version alone is not counted as a change. The cause is Datalib's own implementation (deliberate).

### Reading the copy

One rendered document per merge request, with its description and its discussions unrolled into separate notes. The merge request's own node has `kind = "GitLab MR"` and carries the description. Each note a person wrote is a node of its own: `"GitLab Inline Note"` for a note on the diff, and `"GitLab Discussion Note"` for any other note. Inside the merge request, an `Opening` holds the title and state, and nodes of kind `Part` named "Description", "General discussion" and "Inline comments" hold the description and the notes, with a `Part` named `path:line` for each inline thread. Every note after the first in a discussion is a reply to that first note. Every node of one merge request shares its `document_uuid`, and the merge request sits under its project, a node of kind `GitLab Project` that `project:` finds by its full path. Nothing is rendered as a time series or as occurrences.

## The raw store

The store is `<data_root>/<source id>/ingest/entities.doltlite_db`. GitLab's objects are kept as its REST API (v4) returned them, with two exceptions. A numeric `v=` parameter is removed from every `avatar_url`. Your own user record's `local_time` is moved to `account_bookkeeping.volatile_payload`. Each table's `payload` is one object from one endpoint:

- `account`: from `GET /user`;
- `merge_requests`: from `GET /projects/{id}/merge_requests/{iid}`;
- `discussions`: one discussion from `GET /projects/{id}/merge_requests/{iid}/discussions`, with its `notes` array inside.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a project's path `group/project` | `project_full_path` on `merge_requests` and `discussions` |
| a project's numeric id | `json_extract(payload, '$.project_id')` on `merge_requests` |
| a merge request's number in its project (`!7`, its iid) | `mr_iid`; the `merge_requests.id` is `<path>!<iid>` |
| a merge request's global numeric id | `json_extract(payload, '$.id')` on `merge_requests` |
| a discussion's id (40 hex characters) | `discussions.discussion_id`; the row's `id` is `<path>!<iid>#<discussion id>` |
| a note's id (`#note_<id>` in a link) | inside a `discussions` payload, `$.notes[*].id` |
| a user's username | `$.username` in `account`'s payload; `$.author.username` in a merge request's or a note's payload |

**Who "me" is.** `account` is the account the source signs in as.

```sql
-- Merge requests I opened.
SELECT m.id, m.state, json_extract(m.payload, '$.title') AS title
  FROM merge_requests m, account a
 WHERE json_extract(m.payload, '$.author.username') = json_extract(a.payload, '$.username');
```

**One merge request's notes, in time order, without GitLab's system notes:**

```sql
SELECT d.discussion_id,
       n.value ->> '$.id'              AS note_id,
       n.value ->> '$.author.username' AS author,
       n.value ->> '$.created_at'      AS created_at,
       n.value ->> '$.position.new_path' AS path,
       n.value ->> '$.body'            AS body
  FROM discussions d, json_each(d.payload, '$.notes') n
 WHERE d.project_full_path = :project AND d.mr_iid = :iid
   AND coalesce(n.value ->> '$.system', 0) = 0
 ORDER BY created_at;
```

A note's link is the merge request's `web_url` followed by `#note_<id>`. In a discussion with `individual_note = 1` the note stands alone. Otherwise the notes after the first are replies to it.

**A merge request GitLab no longer serves.** When GitLab answers 404 or 410 for a merge request, the stored copy is kept, and its row in `merge_requests_bookkeeping` and in `listed_change_requests` are removed:

```sql
SELECT m.id FROM merge_requests m
  LEFT JOIN merge_requests_bookkeeping b ON b.id = m.id
 WHERE b.id IS NULL;
```

**What has been looked at.** The download lists merge requests with three lists, then fetches the ones it does not hold:

- `listed_change_requests` is every merge request a list has named, its `version` the newest `updated_at` any list gave it.
- `coverage` records the stretch of `updated_at` each list has looked at.
- A merge request is held when its `merge_requests_bookkeeping.held_version` equals the listed `version`. The query is in the section "Is the copy complete?".

### Is the copy complete?

**1. What the download could not do.** These are the rows that mean something is missing:

```sql
SELECT scope_key, severity, reason, sample FROM problems
 WHERE scope_key LIKE 'merge_requests:%'  -- one merge request did not fetch whole
    OR scope_key LIKE 'listing:search %'  -- a list failed or was refused
    OR scope_key LIKE 'phase:%';          -- the run stopped early (phase:search, phase:fetch)
```

- `merge_requests:<path>!<iid>` means a fetch of that merge request, or of its discussions, failed. It is an `error` when no copy is stored, and a `warning` when an older copy is stored and is now out of date. The next run tries again.
- `listing:search <list>` has these meanings:
  - `error`: the list failed, and that stretch is still to list.
  - `warning` with reason `forbidden`: GitLab refused the token (401 or 403).
- `phase:search` and `phase:fetch` mean the download gave up after rate limits or failures past its budget, or after 25 failed merge requests in a row. A row stays until a later run gets through.

**2. What is still owed.** A merge request is owed when a list named it at an `updated_at` that its stored copy does not have:

```sql
SELECT l.id, l.version, b.held_version, b.attempt_count, b.last_error
  FROM listed_change_requests l
  LEFT JOIN merge_requests_bookkeeping b ON b.id = l.id
 WHERE b.fetched_at_utc IS NULL
    OR b.held_version IS NOT l.version;
```

An empty result means every merge request the lists have named is held whole at the version listed. This is expected to be non-empty after a run capped by `max_mrs`: the rest waits for later runs, and no `problems` row says so.

**3. Whether every list is caught up.** Each of the three lists should have exactly one `coverage` row, with `lo` empty:

```sql
SELECT scope, count(*) AS spans, min(lo) AS lo, max(hi) AS hi
  FROM coverage GROUP BY scope;
```

More than one span, or a non-empty `lo`, is a stretch still to list. A missing list has never run. `hi` is when the last run of that list began.

The newest `sync_runs` row's `status` says how the last run ended. It is `partial` when a list or the fetch loop ended early. A run with `api.merge_requests` set lists nothing, so neither query above covers the merge requests it names.

### `account`

`id` is the account's numeric user id, as text; `payload` is GitLab's
`GET /user` answer, without `local_time`.

### `merge_requests`

One row per merge request the download has fetched.

| column | what it holds |
|---|---|
| `id` | `<project path>!<iid>` |
| `payload` | GitLab's `GET /projects/{id}/merge_requests/{iid}` answer |
| `project_full_path` | the project's path, `group/project` (subgroups included), as it was when the merge request was listed |
| `mr_iid` | the merge request's number in its project |
| `state` | GitLab's state: `opened`, `closed`, `merged` or `locked` |
| `web_url` | the merge request's page |
| `head_sha` | the newest commit of its branch (`diff_refs.head_sha`) |
| `base_sha` | the commit its diff is taken against (`diff_refs.base_sha`) |
| `start_sha` | the target branch's commit when the diff was made (`diff_refs.start_sha`) |
| `source_branch` | its branch's name |
| `target_branch` | the name of the branch it merges into |
| `updated_at` | when GitLab last saw it change, to the millisecond (`2369-04-12T08:15:00.000Z`) |
| `merged_at` | when it was merged; NULL if it was not |

### `discussions`

One row per discussion on a merge request: a thread of notes, or one standalone note. Notes have no table of their own; join a discussion to its merge request on `(project_full_path, mr_iid)`.

| column | what it holds |
|---|---|
| `id` | `<project path>!<iid>#<discussion id>` |
| `payload` | the discussion as GitLab lists it, its `notes` array included |
| `project_full_path` | the project of the merge request it is on |
| `mr_iid` | the number of the merge request it is on |
| `discussion_id` | GitLab's id for the discussion |
| `individual_note` | 1 for a standalone note that cannot be replied to as a thread, 0 for a thread |
| `max_note_updated_at` | the newest `updated_at` among its notes |

### `gitlab_attachments`

Each image uploaded to the merge request's bodies (its description and its notes; GitLab names one as `/uploads/<secret>/<file>`, read under the project), and its copy in
`blobs.sqlite`. The download fetches every one it does not hold, as the
source's own file, with no one letting it load: from the API's `GET /projects/{id}/uploads/{secret}/{file}`, signed in as the source's account. Its type is read from its file name, and only an image, audio or video is kept.

| column | what it holds |
|---|---|
| `id` | `<merge request key>#<url>` |
| `owner_id` | the merge request whose description or comment shows it, keyed as `merge_requests.id` is |
| `name` | the upload's address as the body names it, made absolute |
| `blake3` | the `cas_objects.blake3` holding the copy; NULL until a run fetches it. A row the bodies no longer name is removed when the merge request is stored again |

### `gitlab_remote_media`

Each image the merge request's bodies load from another host, and its copy in
`blobs.sqlite` once a person let it load. An image nobody let load stays
here without bytes and is never fetched.

| column | what it holds |
|---|---|
| `id` | `<merge request key>#<url>` |
| `owner_id` | the merge request that loads it, keyed as `merge_requests.id` is |
| `name` | the URL as it is fetched: absolute, its `&amp;`-style references decoded, its `#fragment` gone |
| `blake3` | the `cas_objects.blake3` holding the copy; NULL until a person lets it load and a run fetches it |

### `listed_change_requests`

One row per merge request a list has named. Nothing was fetched to make it: it is what the list said. A row is removed when GitLab answers 404 or 410 for the merge request.

| column | what it holds |
|---|---|
| `id` | the merge request, keyed as `merge_requests.id` is |
| `version` | the newest `updated_at` any list gave it; NULL when no list gave one |

### `coverage`

The stretches of `updated_at` each list has looked at whole. Every merge request the list returned in such a stretch is in `listed_change_requests`.

| column | what it holds |
|---|---|
| `scope` | `search:created_by_me`, `search:assigned_to_me` or `search:reviewer` |
| `lo` | the oldest `updated_at` of the stretch, as GitLab writes it; empty for the start of time |
| `hi` | the newest `updated_at` of the stretch: the time the sync that covered it began, or a later result's `updated_at` if GitLab's clock was ahead |
