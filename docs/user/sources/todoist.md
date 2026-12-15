# Todoist (`todoist`)

## Todoist

`type = "todoist"` — Todoist's API through latchkey (`api`). Copies
your projects, sections, labels, open tasks and their comments, and the
tasks you have completed. Each project becomes one document: its
comments, then each section's open tasks with their subtasks and
comments, then the section's completed tasks, folded.

Sign in once in the browser; latchkey reads your API token from
Todoist's settings for you:

```sh
latchkey auth browser todoist
```

Or copy the API token yourself (**Settings** → **Integrations** →
**Developer**) to your clipboard and store it:

```sh
latchkey auth set todoist -H "Authorization: Bearer $(pbpaste)"
```

The token can change your tasks as well as read them; Todoist has no
read-only token. The download only reads.

An empty `api` table copies everything. Completed tasks are read back
to the day you joined Todoist, a quarter at a time; set `since` (a
day, an RFC 3339 instant, or an offset from the sync such as `"-90d"`)
to stop sooner, or `completed = false` to leave them out. Each sync
after the first reads only what changed; one with nothing new is a
single request.

Nothing is deleted from the copy: a task, project or comment you delete
is kept, marked deleted, and left out of the documents. Not copied: the
files attached to comments (their links are kept), comments on tasks
completed before the first sync, and filters, reminders and the
activity log. An archived project's own node may be missing; its
completed tasks still come, in a document titled by the project's id.

### Limitations

- **With no `api` table in the step's params, nothing is downloaded.**
  An empty `[steps.params.api]` copies everything below; leaving the
  table out plans no download at all. Cause: Datalib's own
  implementation (the download runs only when `api` is present).
  Changes it: add `[steps.params.api]`.
- **By default the copy holds every active project, section, open task,
  comment and personal label, and every task completed since the day
  the account joined Todoist.** This includes shared projects and the
  people who share them (collaborators). Not asked for at all: filters,
  reminders, view options, workspaces and the activity log. Cause:
  Datalib's own implementation (the `resource_types` it asks `/sync`
  for). Nothing in the config changes it.
- **`since` limits only the completed tasks.** Every open task, project,
  section and comment comes in the first sync whatever `since` says,
  because `/sync` answers with all active data and has no date filter.
  `since` (a day, an RFC 3339 instant, or an offset such as `"-90d"`)
  only stops the read of completed tasks; without it that read goes
  back to the account's `joined_at`. Cause: the service's API (`POST
  /sync` has no time window). `completed = false` (default `true`)
  turns the completed-task read off; tasks already stored stay.
- **Comments on a task that was completed before the first sync are not
  copied.** `/sync` sends comments on active tasks only, and the
  completed-tasks endpoint carries only a count (`note_count`).
  Comments on a task completed after the first sync are kept, because
  they arrived while the task was open. Cause: the service's API, plus
  Datalib's own implementation (it does not make the
  `GET /comments?task_id=` call per task that would fetch them).
  Nothing in the config changes it.
- **An archived project may be missing, and its open tasks with it.**
  A full sync sends only active data, and `GET /projects/archived` is
  not read. Its completed tasks still come, and render puts them in a
  document titled `Project <id>` that says the project was not sent.
  Cause: the service's API, plus Datalib's own implementation (the
  archived-projects endpoint is not called). Nothing in the config
  changes it.
- **Files attached to comments are not downloaded.** The comment's
  `file_attachment` is kept as Todoist sent it, URL included, and the
  document links to that URL. Cause: Datalib's own implementation.
  Nothing changes it.
- **Shared labels appear only as names on the tasks that carry them.**
  The `labels` table holds personal labels only. Cause: the service's
  API. Nothing changes it.
- **Reactions on comments are stored but not shown.** They are in the
  comment's payload (`reactions`); the document and grid leave them
  out. Cause: Datalib's own implementation.
- **Edits to open tasks, projects, sections and comments are seen on
  the next sync, with no time limit.** `/sync` sends everything that
  changed since the last token. A task re-opened after completion
  shows as open again.
- **A completed task's row from the completed-tasks list is read once
  and not read again.** Each stretch of completion time is read once
  and then marked as read; later syncs read only the time since the
  last one. A change made later to a task completed before the first
  sync reaches the copy only if `/sync` reports it. Whether `/sync`
  reports an edit or a deletion of such a task has not been checked
  against a real account. Cause: the service's API (the completed list
  has no "changed since" form) and Datalib's own implementation.
  Nothing in the config changes it.
- **Nothing is ever removed from the copy.** A project, section, task,
  comment or label deleted in Todoist is kept with `is_deleted: true`,
  as `/sync` sent it, and left out of the documents. A deleted project's
  document is removed. `when_deleted_upstream` is not offered. Cause:
  the service's API reports deletions as records, and Datalib keeps
  them.
- **A person who neither is the account nor shares a project now is
  shown as "Todoist user <id>".** Names and emails come only from the
  account's own record and from `collaborators`. Cause: the service's
  API. Nothing changes it.
- **Whether each completion of a recurring task is listed has not been
  checked.** Completing a recurring task moves its due date and leaves
  it open, so the open task shows only its next due date. Cause: the
  service's API.
- **If `/sync` fails, the whole run stores nothing.** Any answer other
  than success fails the run and keeps the old sync token, so the next
  run asks again from the same point. What Todoist answers for a sync
  token it no longer accepts has not been seen; if it answers an error,
  every run fails the same way. Cause: Datalib's own implementation.
- **If the account's record has no `joined_at` and `since` is not set,
  completed tasks are not read**, and a problem row says so. Cause:
  Datalib's own implementation (it needs a start date). Set `since` to
  read them.
- **A first sync of an old account makes many requests.** The
  completed-tasks endpoint answers for at most three months at a time,
  so the read is cut into twelve-week windows, newest first, with up to
  200 tasks a page: an account ten years old costs about 44 requests
  before counting extra pages. Todoist allows 100 full syncs and 1000
  incremental syncs per user per 15 minutes; a rate-limited request
  waits as long as Todoist asks, up to 10 minutes when the wait is
  named in the error body. Cause: the service's API. A run with nothing
  new is one request.

### Reading the copy

Each Todoist **project** is one document: its comments, then each
section in Todoist's order, each section's open tasks as a tree
(subtasks under their parent), each task's comments after it, then the
section's completed tasks, newest first, folded under "✓ N completed".
Tasks in no section, or in a deleted section, come first, under no
heading. A subtask whose parent is completed, deleted or in another
project is shown at the top level. Nodes have the kinds
`Todoist Project` (the document), `Todoist Task` and `Todoist Comment`.
A task in a section sits under the section, a node of kind `Todoist
section`; a project sits under the project above it; `project:` finds a
project by name, with everything under it. Nothing is rendered as a
time series.

The raw store is `<data_root>/<source id>/ingest/entities.doltlite_db`.
Open tasks are in `items`; completed tasks are in `completed_items`,
and a task completed after the first sync is in both. When a task is
in both, the `items` row is the current one. "Me" is the one row of
`user`: its `id` is the user id that tasks and comments name in
`added_by_uid`, `responsible_uid` and `posted_uid`. A task names its
labels by name, not by `labels.id`.

## The raw store

Todoist's objects are kept as its API v1 returned them: `payload` is
the object from `POST /sync` (the user, projects, sections, items,
notes, project_notes, labels and collaborators lists), or, in
`completed_items`, from `GET /tasks/completed/by_completion_date`. The
tables keep `/sync`'s names: `items` are tasks and `notes` are comments
on tasks. Every table but `sync_state` and `coverage` is just `id` and
`payload`; there are no promoted columns, so every filter goes through
`json_extract`. Todoist's ids are opaque strings.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| the account's user id | `user.id`; `user_id`, `added_by_uid`, `responsible_uid` in a task's payload; `posted_uid` in a comment's |
| a project id | `projects.id`; `project_id` in a task's, section's or project comment's payload |
| a section id | `sections.id`; `section_id` in a task's payload |
| a task id | `items.id`, `completed_items.id` (the same id for the same task); `parent_id` in a subtask's payload; `item_id` in a comment's |
| a comment id | `notes.id` (on a task), `project_notes.id` (on a project) |
| a label | its name, in a task's `labels` array; `labels.id` is not used by tasks |
| a collaborator's user id | `collaborators.id` |

A task's link is `https://app.todoist.com/app/task/<id>`. **"Me"** is
the `user` row; `collaborators` may list the account too.

**A task's current state.** Take the `items` row when there is one,
else the `completed_items` row. It is completed when the `items` row
says `checked`, or when only `completed_items` has it; leave out a row
with `is_deleted`.

```sql
SELECT t.id,
       t.payload ->> '$.content'    AS content,
       t.payload ->> '$.project_id' AS project_id,
       CASE WHEN t.src = 'completed' OR t.payload ->> '$.checked' THEN 1 ELSE 0 END AS done,
       t.payload ->> '$.completed_at' AS completed_at
  FROM (SELECT id, payload, 'open' AS src FROM items
        UNION ALL
        SELECT id, payload, 'completed' FROM completed_items c
         WHERE NOT EXISTS (SELECT 1 FROM items i WHERE i.id = c.id)) t
 WHERE NOT coalesce(t.payload ->> '$.is_deleted', 0);
```

**Open tasks assigned to me:**

```sql
SELECT i.id, i.payload ->> '$.content', i.payload -> '$.due' AS due
  FROM items i, user u
 WHERE i.payload ->> '$.responsible_uid' = u.id
   AND NOT coalesce(i.payload ->> '$.checked', 0)
   AND NOT coalesce(i.payload ->> '$.is_deleted', 0);
```

**Tasks with a label** (by its name):

```sql
SELECT i.id, i.payload ->> '$.content'
  FROM items i, json_each(i.payload, '$.labels') l
 WHERE l.value = 'errands';
```

**Comments on one task, oldest first:**

```sql
SELECT n.id, n.payload ->> '$.posted_uid', n.payload ->> '$.posted_at', n.payload ->> '$.content'
  FROM notes n
 WHERE n.payload ->> '$.item_id' = :task_id AND NOT coalesce(n.payload ->> '$.is_deleted', 0)
 ORDER BY n.payload ->> '$.posted_at';
```

**Nothing is ever deleted from these tables**: a record Todoist deleted
stays with `is_deleted: true`. Filter on it.

**Set aside from the payload** (in `volatile_payload`): a task's
`day_order` (in `items` and `completed_items`); the account's `karma`,
`karma_trend`, `completed_count`, `completed_today`, `status` and
`features`. **Never stored**: the account's `token`, `websocket_url`
(which carries the token) and `urgent_reminder_device`. A task's
`labels` are sorted by name before storing.

The `user` row's `user_bookkeeping.fetched_at_utc` is when the account
was first stored, not when it was last read: `/sync` sends the account
every time, and it is stamped only once. Only `completed_items_bookkeeping`
has a `held_version`: the task's `updated_at`, else its `completed_at`.

### Is the copy complete?

1. **The newest run, and the problems.** A run whose `/sync` failed
   ends `error` and stored nothing. A run whose read of completed tasks
   failed part-way still ends `ok`; only `problems` shows it.

   ```sql
   SELECT status, started_at_utc, json(summary) FROM sync_runs ORDER BY run_id DESC LIMIT 1;

   SELECT scope_key, severity, reason, sample FROM problems
    WHERE scope_key IN ('listing:completed_items', 'phase:completed_items',
                        'phase:credential', 'phase:gave_up')
       OR severity = 'error';
   ```

   - `listing:completed_items`: a page of completed tasks failed, so
     older completed tasks were not read. The next run carries on.
   - `phase:completed_items`: completed tasks were not read at all
     (no `joined_at` and no `since`).
   - `phase:credential`, `phase:gave_up`: Todoist stopped answering
     after `/sync` had landed; the rest of the read waits for the next
     run.

2. **What is still owed.** Open tasks, projects, sections and comments
   keep no owed-record list: `/sync` either landed (there is a
   `sync_state` row and the newest run did not end `error`) or it
   did not. Completed tasks are owed for any stretch of time
   `coverage` does not hold, between the floor (`api.since` in
   `sync_runs.config`, else the account's `joined_at`) and the start
   of the newest run:

   ```sql
   SELECT (SELECT count(*) FROM sync_state) AS synced,
          (SELECT count(*) FROM coverage WHERE scope = 'completed_items') AS spans,
          (SELECT min(lo) FROM coverage WHERE scope = 'completed_items') AS read_back_to,
          (SELECT max(hi) FROM coverage WHERE scope = 'completed_items') AS read_up_to,
          (SELECT substr(payload ->> '$.joined_at', 1, 19) || 'Z' FROM user) AS joined_at,
          (SELECT config ->> '$.api.since' FROM sync_runs ORDER BY run_id DESC LIMIT 1) AS since;
   ```

   The completed tasks are whole when `spans` is 1 and `read_back_to`
   is at or before the floor. More than one span means a hole between
   them; `read_back_to` later than the floor means the oldest part has
   not been read yet. With `api.completed = false` (in `sync_runs.config`)
   there is no coverage on purpose. A task completed after `read_up_to`
   is read by the next run.

### `user`

One row: the account the source signs in as.

| column | what it holds |
|---|---|
| `id` | Todoist's user id |
| `payload` | the `user` object from `/sync` (`email`, `full_name`, `joined_at`, `inbox_project_id`, `tz_info`, …), without its token fields |

### `projects`

One row per project `/sync` has sent, deleted and archived ones
included.

| column | what it holds |
|---|---|
| `id` | the project id |
| `payload` | the project (`name`, `description`, `parent_id`, `child_order`, `shared`, `inbox_project`, `is_archived`, `is_deleted`, `created_at`, `updated_at`, …) |

### `sections`

One row per section of a project.

| column | what it holds |
|---|---|
| `id` | the section id |
| `payload` | the section (`name`, `project_id`, `section_order`, `is_archived`, `is_deleted`, `added_at`, `updated_at`, …) |

### `items`

One row per task `/sync` has sent: every open task, and any task
completed or deleted after the first sync, as `/sync` last reported it.

| column | what it holds |
|---|---|
| `id` | the task id |
| `payload` | the task (`content`, `description`, `project_id`, `section_id`, `parent_id`, `child_order`, `priority` (4 is the app's p1), `due`, `deadline`, `duration`, `labels`, `added_by_uid`, `responsible_uid`, `checked`, `is_deleted`, `added_at`, `updated_at`, `completed_at`, …) |

### `completed_items`

One row per completed task, as the completed-tasks endpoint lists it.

| column | what it holds |
|---|---|
| `id` | the task id, the same as in `items` |
| `payload` | the completed task: the task fields above plus `completed_by_uid`, `completed_count`, `postponed_count`, `note_count` |

### `notes`

One row per comment on a task.

| column | what it holds |
|---|---|
| `id` | the comment id |
| `payload` | the comment (`item_id`, `posted_uid`, `posted_at`, `content`, `file_attachment`, `reactions`, `uids_to_notify`, `is_deleted`) |

### `project_notes`

One row per comment on a project.

| column | what it holds |
|---|---|
| `id` | the comment id |
| `payload` | the comment, as in `notes` but with `project_id` in place of `item_id` |

### `labels`

One row per personal label.

| column | what it holds |
|---|---|
| `id` | the label id |
| `payload` | the label (`name`, `color`, `item_order`, `is_favorite`, `is_deleted`, …) |

### `collaborators`

One row per person who shares a project with the account.

| column | what it holds |
|---|---|
| `id` | their user id |
| `payload` | `email`, `full_name`, `timezone`, `image_id` |

### `sync_state`

One row: the position the next `/sync` starts from.

| column | what it holds |
|---|---|
| `id` | always `sync` |
| `sync_token` | the token the last `/sync` answer carried, written in the transaction that stored that answer |
| `full_sync_date_utc` | when Todoist generated the last full sync it sent, as Todoist wrote it; kept from the last full sync while incremental ones carry none |

### `coverage`

The stretches of completion time the read of completed tasks has read
whole: every task Todoist listed as completed in a stretch is stored.
Touching stretches are merged, so a store that has read everything
since its start has one row.

| column | what it holds |
|---|---|
| `scope` | `completed_items` |
| `lo` | the start of the stretch, `YYYY-MM-DDTHH:MM:SSZ` in UTC |
| `hi` | its end, the same way: the start time of the run that read it |
