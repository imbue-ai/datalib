# Linear (`linear`)

## Linear

`type = "linear"` — Linear's GraphQL API through latchkey (`api`).
Copies one workspace: issues with their history, comments, documents,
project updates and attachments, plus the teams, people, states,
labels, cycles, projects, milestones and initiatives they refer to.
Nothing is rendered; each kind of object is a table of the objects as
Linear sent them.

Sign in once in the browser:

```sh
latchkey auth browser linear
```

Or make a personal API key in Linear (**Settings** → **Security &
access** → **Personal API keys**; read access is enough) and store it
without `Bearer`:

```sh
latchkey auth set linear -H "Authorization: lin_api_…"
```

An empty `api` table copies the whole workspace. To copy part of it,
name teams by key or name in `teams` and projects by name in
`projects`. An issue is copied when its team or its project is named,
and most issues belong to no project, so name their teams. A name that
matches nothing selects nothing and shows as a problem on the source.
The first sync copies everything, newest first. Each sync after that
reads only what changed since, and for a quiet workspace that takes
seconds.

Archived objects are copied too, and nothing is deleted from the copy:
an object Linear deletes stays as it was last fetched. Files uploaded
into Linear (`uploads.linear.app` links) are not copied.

### Limitations

- **With nothing set, the whole workspace is copied, its whole history included.**
  An empty `api` table copies every team's issues, comments, documents,
  project updates and attachments, archived ones too. Linear has no
  `since` option: every record ever written is read on the first sync,
  however old. Cause: Datalib's own implementation (the config has no
  date bound). Nothing changes it, except naming `teams` or `projects`.
- **Naming `projects` alone leaves out most issues.** With `teams` or
  `projects` set, an issue is copied only when its team is in `teams`
  or its project is in `projects`, and most issues belong to no
  project. Cause: Datalib's own implementation, by design. Name the
  teams.
- **With a narrowed selection, some kinds of record are still copied
  for the whole workspace, and some are left out entirely.** Teams,
  people, workflow states, labels, project statuses and initiatives are
  always copied whole. Comments on documents and on initiatives, and
  documents that belong to an initiative or an issue rather than to a
  chosen team or project, are left out. Cycles are kept only for the
  chosen teams, so an issue brought in by a named project can point at
  a cycle the copy does not hold. Cause: Datalib's own implementation
  (the filters it sends Linear). Nothing changes it but copying the
  whole workspace.
- **Every attachment in the workspace is read even when the selection
  is narrowed.** Linear's API cannot filter attachments by their
  issue's team, so all of them are listed and the ones outside the
  selection are dropped after reading. Cause: the service's API
  (`attachments` takes no team filter). It costs requests on the first
  sync, and on later syncs only for attachments that changed.
- **Changing `teams` or `projects` reads every walked kind of record
  again from the newest.** What has been read is recorded per
  selection, so a new selection starts over. Records already held
  unchanged are not written again, so the cost is requests, not disk.
  Cause: Datalib's own implementation.
- **An edit is seen on the next sync, provided Linear moves the
  record's `updatedAt`.** Issues, comments, documents, project updates
  and attachments are read newest first by `updatedAt`, down to where
  the last sync reached, so an edit that moves `updatedAt` is picked up
  on the next sync. The small lists (teams, people, states, labels,
  project statuses, cycles, projects, milestones, initiatives) are read
  whole on every sync, so every change to them is seen. Cause: the
  service's API ordering. Nothing changes it.
- **A new relation between issues can be missed until the issue next
  changes.** Linear does not always move an issue's `updatedAt` when a
  relation is added, and relations are read only with their issue.
  Cause: the service's API. Nothing changes it.
- **A history entry Linear writes after the issue's own last update
  can be missed until the issue next changes.** On a real workspace, 2
  of 50 issues had such an entry, up to a minute later. Cause: the
  service's API (history is read again only when the issue's
  `updatedAt` moves). Nothing changes it.
- **Deletions are never noticed.** An archived record is still listed,
  with `archivedAt` set. A record Linear deletes outright stays in the
  copy as it was last fetched. A record that leaves a narrowed
  selection (an issue moved to a team that is not chosen) also stays,
  as it was before the move. `when_deleted_upstream` is not offered.
  Cause: Datalib's own implementation (nothing is ever removed).
- **Files uploaded into Linear are not copied.** Links to
  `uploads.linear.app` in descriptions and comments stay as links; the
  files need the credential to download, and nothing downloads them.
  Cause: Datalib's own implementation. Nothing changes it.
- **Some kinds of Linear object are not copied at all.** Only teams,
  people, workflow states, labels, project statuses, cycles, projects,
  project milestones, initiatives, issues, issue history, comments,
  documents, project updates and attachments are copied. Initiative
  updates, customers and customer requests, releases, notifications,
  favorites, views and templates are not (a comment's or a history
  entry's id for one of them can still appear). Cause: Datalib's own
  implementation.
- **Some fields are left out on purpose.** Anything that depends on who
  is asking (`isMe`, `favorite`, `subscribers`, anything `viewer…`),
  the AI summaries Linear regenerates on its own (`aiAnalysis`,
  `activitySummary`, `summary`), and the collaborative-editing state
  (`descriptionState`, `contentState`, `bodyData`), which holds the
  same text as the markdown field. One consequence: the copy does not
  record which person is the account it signed in as. Cause: Datalib's
  own implementation, by design.
- **A few lists inside a record are cut off without notice.** An
  issue's relations stop at 50, a project's teams at 50 and its members
  at 100, an initiative's projects at 100. Only the relations an issue
  holds itself are read (`relations`), not the ones other issues hold
  pointing at it (`inverseRelations`); to find what blocks an issue,
  look in the other issues' relations. Cause: Datalib's own
  implementation (the query asks for one page and no more). Nothing
  changes it.
- **An issue whose history did not finish fetching keeps that gap
  until the issue changes again.** An issue carries its first 50
  history entries; the rest are fetched separately. If that fetch
  fails, the issue is still stored as up to date, so later syncs do not
  try again until its `updatedAt` moves, and the problem row it left
  (`issues:<issue id>`) is never cleared, even after a later
  fetch succeeds. Cause: Datalib's own implementation.
- **A first sync of a large workspace takes minutes, not hours.**
  Measured: 10,551 issues, 12,247 comments and 56,161 history entries
  took 425 requests and about 6 minutes; a sync after it with nothing
  changed took 25 requests and 13 seconds. Linear allows 2,500
  requests an hour per user. A rate-limit refusal that names its wait
  is waited out, however long; one that names no wait ends the sync
  early, and the next sync carries on. Cause: the service's API.

### Reading the copy

Nothing is rendered: Linear's issues are not in the Library's tree or
in search. Its Items count on the Manage screen is the number of rows in
`issues`. The copy is the raw store,
`<data_root>/<source id>/ingest/entities.doltlite_db`: one table per
kind of Linear object, each row `(id, payload)`, `payload` the object
as Linear's GraphQL API returned it. The main records are in `issues`,
`comments`, `issue_history` and `documents`.

Two things agents get wrong:

- **`updatedAt`, sort orders, progress series and counts are not in
  `payload`.** They are moved to `<table>_bookkeeping.volatile_payload`.
  For issues, comments, documents, project updates and attachments,
  `<table>_bookkeeping.held_version` is the record's `updatedAt`.
- **References are ids.** Another object is stored as `{ "id": … }`
  (`$.team.id`, `$.state.id`, `$.assignee.id`), or on comments and
  history as a plain id field (`$.issueId`, `$.toStateId`). Join to the
  other table's `id`. An issue's history is not inside the issue's
  payload: it is in `issue_history`, joined on `$.issue.id`. The store
  does not say which person is "me"; match `users` by the email the
  person signs in to Linear with.

## The raw store

Linear's objects are kept as its GraphQL API (`api.linear.app/graphql`)
returned them: `payload` is one node of the connection the table is
named for (`issues`, `comments`, `documents`, `projectUpdates`,
`attachments`, `teams`, `users`, `workflowStates`, `issueLabels`,
`projectStatuses`, `cycles`, `projects`, `projectMilestones`,
`initiatives`), asked for with `includeArchived: true`, so archived
records are here with `archivedAt` set. A reference to another object is
stored as `{ "id": "…" }` and nothing else. A list of ids Linear returns
in no particular order (`labelIds`, and connections such as
`teams.nodes`) is sorted by id. There is no render step; these tables
are the whole copy.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| an issue's uuid | `issues.id`; `$.issueId` on a comment; `$.issue.id` on a history entry and an attachment |
| an issue key (`ENG-123`) | `$.identifier` in `issues.payload`; earlier keys, from before a move, in `$.previousIdentifiers` |
| a team id, or its key (`ENG`) | `teams.id`, `$.key` in its payload; `$.team.id` on issues, cycles, workflow states, labels |
| a person | `users.id`; `$.assignee.id`, `$.creator.id` on an issue; `$.user.id` on a comment or project update; `$.actorId` on a history entry |
| a workflow state | `workflow_states.id`; `$.state.id` on an issue; `$.fromStateId`, `$.toStateId` on a history entry |
| a label | `issue_labels.id`; an entry of `$.labelIds` on an issue |
| a project | `projects.id` (`$.slugId` is the id in its URL); `$.project.id` on an issue, document, milestone, project update |
| a cycle | `cycles.id`; `$.cycle.id` on an issue |
| a comment's parent | `$.parentId` names the comment it replies to |
| a document's text, from a comment on it | `$.documentContentId` on the comment equals `$.documentContentId` on the document |

**"Me".** The store does not record which person the source signs in
as: Linear's `isMe` and `viewer` are not asked for, because they
depend on who is asking. Find the person in `users` by the email they
sign in with (`$.email`).

**Set aside from the payload** (in `volatile_payload`): `updatedAt` on
every table. Also: a team's `issueCount` and `activeCycle`; a person's
`lastSeen`, `statusEmoji`, `statusLabel`, `statusUntilAt` and
`createdIssueCount`; a label's `lastAppliedAt`; a cycle's `progress`,
`issueCountHistory`, `completedIssueCountHistory`, `scopeHistory`,
`completedScopeHistory` and `inProgressScopeHistory`; a project's
`sortOrder`, `prioritySortOrder`, `scope`, `lastUpdate`,
`resourceCount` and the same six series; a milestone's `sortOrder` and
`progress`; an initiative's `sortOrder`, `prioritySortOrder` and
`lastUpdate`; an issue's `sortOrder`, `prioritySortOrder`,
`subIssueSortOrder` and `customerTicketCount`; a document's
`sortOrder`; a project update's `isStale` and `commentCount`.

**The sidecar's stamps mean different things on two kinds of table.**
The tables read whole every run (`teams`, `users`, `workflow_states`,
`issue_labels`, `project_statuses`, `cycles`, `projects`,
`project_milestones`, `initiatives`) and `issue_history` stamp
`fetched_at_utc` only the first time a row is seen, and keep no
`held_version`. The walked tables (`issues`, `comments`, `documents`,
`project_updates`, `attachments`) stamp it each time the record is
written, and `held_version` is its `updatedAt`.

Open issues with their state and assignee, newest change first:

```sql
SELECT i.payload ->> '$.identifier' AS issue,
       i.payload ->> '$.title' AS title,
       s.payload ->> '$.name' AS state,
       u.payload ->> '$.name' AS assignee,
       b.held_version AS updated_at
  FROM issues i
  JOIN issues_bookkeeping b ON b.id = i.id
  LEFT JOIN workflow_states s ON s.id = i.payload ->> '$.state.id'
  LEFT JOIN users u ON u.id = i.payload ->> '$.assignee.id'
 WHERE i.payload ->> '$.archivedAt' IS NULL
   AND s.payload ->> '$.type' NOT IN ('completed', 'canceled')
 ORDER BY b.held_version DESC;
```

An issue's comments, oldest first, with who wrote each and which one
it replies to:

```sql
SELECT c.id, c.payload ->> '$.parentId' AS reply_to,
       c.payload ->> '$.createdAt' AS created_at,
       u.payload ->> '$.name' AS author,
       c.payload ->> '$.body' AS body
  FROM comments c
  JOIN issues i ON i.id = c.payload ->> '$.issueId'
  LEFT JOIN users u ON u.id = c.payload ->> '$.user.id'
 WHERE i.payload ->> '$.identifier' = 'ENG-123'
 ORDER BY c.payload ->> '$.createdAt';
```

An issue's state changes, from its history:

```sql
SELECT h.payload ->> '$.createdAt' AS at,
       a.payload ->> '$.name' AS by,
       f.payload ->> '$.name' AS from_state,
       t.payload ->> '$.name' AS to_state
  FROM issue_history h
  JOIN issues i ON i.id = h.payload ->> '$.issue.id'
  LEFT JOIN users a ON a.id = h.payload ->> '$.actorId'
  LEFT JOIN workflow_states f ON f.id = h.payload ->> '$.fromStateId'
  LEFT JOIN workflow_states t ON t.id = h.payload ->> '$.toStateId'
 WHERE i.payload ->> '$.identifier' = 'ENG-123'
   AND h.payload ->> '$.toStateId' IS NOT NULL
 ORDER BY at;
```

**What is not mirrored**: files uploaded into Linear
(`uploads.linear.app`); kinds of object other than the tables below
(initiative updates, customers, releases, notifications, views); with
`teams` or `projects` set, issues outside them, comments on documents
and initiatives, and documents that belong to neither a chosen team nor
a kept project; an issue's relations past 50, a project's teams past 50
and members past 100, an initiative's projects past 100, and every
issue's `inverseRelations`. Nothing is ever removed: a record Linear
deletes stays as last fetched.

### Is the copy complete?

How to tell whether the Linear copy is complete.

**1. Problems.** Every row means something is missing or late:

```sql
SELECT scope_key, severity, reason, sample, changed_at_utc
  FROM problems
 WHERE scope_key LIKE 'listing:%' OR scope_key LIKE 'phase:%'
    OR scope_key LIKE 'record:%' OR scope_key LIKE 'config:%'
 ORDER BY changed_at_utc DESC;
```

- `listing:<table>`: a list or a walk of that table stopped part way
  (a request failed). For a walked table the next sync carries on from
  where it stopped. Cleared by the next sync that ends without stopping
  early.
- `phase:credential`, `phase:rate_limit`, `phase:gave_up`: the sync
  stopped early (the sign-in was refused, Linear refused for its rate
  limit without saying how long to wait, or Linear kept failing). What
  it fetched is kept. Cleared by the next sync that ends without
  stopping early.
- `issues:<issue id>`: that issue is stored, but its history
  past the first 50 entries did not all come. This row is never
  cleared on its own; whether it still holds, look at the issue's
  `issue_history` rows.
- `config:teams:<name>`, `config:projects:<name>`: a name in the
  config matched nothing in the workspace, so it selected nothing.

**2. What is still unread.** Linear's download keeps no list of what
upstream has; what it records is which stretches of `updatedAt` each
walked table has been read over, in `coverage`. A table is read down
to its oldest record when its scope has one row whose `lo` is empty:

```sql
SELECT scope, count(*) AS stretches,
       min(lo) = '' AS reaches_oldest,
       max(hi) AS newest_seen
  FROM coverage
 GROUP BY scope;
```

A scope with `stretches` above 1, or `reaches_oldest` 0, has a stretch
of older changes not yet read; the next sync reads it after what is
new. Rows under a selection key the config no longer uses (`all`
beside a hex key, or two hex keys) are from an earlier choice of teams
and projects, and are not read any more. The small lists have no
coverage: they are read whole every sync. Nothing in the store says
what changed upstream after the newest sync; how recent the copy is as
a whole is the `started_at_utc` of the newest `sync_runs` row whose
`status` is `ok`:

```sql
SELECT run_id, started_at_utc, status, summary FROM sync_runs ORDER BY run_id DESC LIMIT 5;
```

A sync that could not read the list of teams or projects stops before
reading anything else, and its row says `error`.

### `teams`

One row per team in the workspace, read whole every run.

| column | what it holds |
|---|---|
| `id` | Linear's team id |
| `payload` | the team: `name`, `key`, `displayName`, `description`, `timezone`, cycle and triage settings, `parent`, `defaultIssueState`, `triageIssueState` |

### `users`

One row per person in the workspace, deactivated ones included
(`includeDisabled: true`), read whole every run.

| column | what it holds |
|---|---|
| `id` | Linear's user id |
| `payload` | the person: `name`, `displayName`, `email`, `avatarUrl`, `title`, `timezone`, `active`, `admin`, `owner`, `guest`, `app`, `url`, `disableReason` |

### `workflow_states`

One row per workflow state (a column of a team's board), read whole
every run.

| column | what it holds |
|---|---|
| `id` | Linear's state id |
| `payload` | the state: `name`, `type` (`triage`, `backlog`, `unstarted`, `started`, `completed`, `canceled`), `color`, `description`, `position`, `team` |

### `issue_labels`

One row per label, workspace-wide and per team, read whole every run.

| column | what it holds |
|---|---|
| `id` | Linear's label id |
| `payload` | the label: `name`, `description`, `color`, `isGroup`, `team` (empty for a workspace label), `parent` (its group), `creator` |

### `project_statuses`

One row per project status the workspace defines, read whole every run.

| column | what it holds |
|---|---|
| `id` | Linear's project status id |
| `payload` | the status: `name`, `type`, `color`, `description`, `position`, `indefinite` |

### `cycles`

One row per cycle, read whole every run; with `teams` or `projects`
set, only the chosen teams' cycles.

| column | what it holds |
|---|---|
| `id` | Linear's cycle id |
| `payload` | the cycle: `number`, `name`, `description`, `startsAt`, `endsAt`, `completedAt`, `autoArchivedAt`, `team` |

### `projects`

One row per project, read whole every run; with `teams` or `projects`
set, the named projects and every project a chosen team works on.

| column | what it holds |
|---|---|
| `id` | Linear's project id |
| `payload` | the project: `name`, `description`, `content` (its markdown), `slugId`, `url`, `priority`, `health`, dates (`startDate`, `targetDate`, `startedAt`, `completedAt`, `canceledAt`), `trashed`, `labelIds`, `status`, `creator`, `lead`, `convertedFromIssue`, `teams.nodes` (up to 50), `members.nodes` (up to 100) |

### `project_milestones`

One row per project milestone, read whole every run; only milestones of
kept projects.

| column | what it holds |
|---|---|
| `id` | Linear's milestone id |
| `payload` | the milestone: `name`, `description`, `targetDate`, `status`, `project` |

### `initiatives`

One row per initiative, read whole every run, whatever the selection.

| column | what it holds |
|---|---|
| `id` | Linear's initiative id |
| `payload` | the initiative: `name`, `description`, `content`, `slugId`, `url`, `status`, `priority`, `targetDate`, `startedAt`, `completedAt`, `health`, `trashed`, `labelIds`, `owner`, `creator`, `parentInitiative`, `projects.nodes` (up to 100) |

### `issues`

One row per issue, read newest first by `updatedAt`.

| column | what it holds |
|---|---|
| `id` | Linear's issue id (a uuid) |
| `payload` | the issue: `identifier` (`ENG-123`), `number`, `title`, `description` (markdown), `priority`, `estimate`, the lifecycle stamps (`createdAt`, `startedAt`, `completedAt`, `canceledAt`, `dueDate`, the SLA stamps…), `trashed`, `labelIds`, `previousIdentifiers`, `reactionData`, `url`, `branchName`, references (`team`, `cycle`, `project`, `projectMilestone`, `creator`, `assignee`, `delegate`, `state`, `parent`, `sourceComment`, `botActor`…), and `relations.nodes` (up to 50, each `id`, `type`, `relatedIssue`). Its history is not here but in `issue_history` |

### `issue_history`

One row per entry of an issue's history: one change to the issue.

| column | what it holds |
|---|---|
| `id` | Linear's history entry id |
| `payload` | the entry: `createdAt`, `actorId`, `issue`, and the `from…`/`to…` pair of whatever changed (`fromStateId`/`toStateId`, `fromAssigneeId`/`toAssigneeId`, `fromTitle`/`toTitle`, `fromPriority`, `fromProjectId`, `fromCycleId`, `fromDueDate`…), `addedLabelIds`, `removedLabelIds`, `relationChanges`, `archived`, `trashed`, `autoClosed`, `autoArchived`, `botActor` |

### `comments`

One row per comment, read newest first by `updatedAt`.

| column | what it holds |
|---|---|
| `id` | Linear's comment id |
| `payload` | the comment: `body` (markdown), `createdAt`, `editedAt`, `resolvedAt`, `quotedText`, `reactionData`, `url`, what it is on (`issueId`, `projectUpdateId`, `initiativeUpdateId`, `projectId`, `initiativeId`, `documentContentId`), `parentId`, `resolvingCommentId`, `user`, `externalUser`, `resolvingUser`, `onBehalfOf`, `botActor` |

### `documents`

One row per document, read newest first by `updatedAt`.

| column | what it holds |
|---|---|
| `id` | Linear's document id |
| `payload` | the document: `title`, `content` (markdown), `documentContentId`, `slugId`, `url`, `icon`, `color`, `hiddenAt`, `trashed`, `creator`, `owner`, `updatedBy`, and what it belongs to (`project`, `initiative`, `issue`, `release`) |

### `project_updates`

One row per project update (a status post on a project), read newest
first by `updatedAt`.

| column | what it holds |
|---|---|
| `id` | Linear's project update id |
| `payload` | the update: `body` (markdown), `editedAt`, `slugId`, `shortSummary`, `health`, `isDiffHidden`, `diffMarkdown`, `reactionData`, `url`, `project`, `user` |

### `attachments`

One row per attachment: a link or integration record on an issue (a
pull request, a Slack thread, a URL), read newest first by
`updatedAt`. Not the file bytes of an upload.

| column | what it holds |
|---|---|
| `id` | Linear's attachment id |
| `payload` | the attachment: `title`, `subtitle`, `url`, `metadata`, `source`, `sourceType`, `groupBySource`, `creator`, `externalUserCreator`, `originalIssue`, `issue` (its `id` only) |

### `coverage`

The stretches of `updatedAt` each walked table has been read over, for
one selection. Everything Linear listed in a stretch is stored.

| column | what it holds |
|---|---|
| `scope` | `<table>:<selection>`: the table is `issues`, `comments`, `documents`, `project_updates` or `attachments`; the selection is `all` for the whole workspace, otherwise 16 hex characters naming the chosen teams and projects |
| `lo` | the oldest `updatedAt` in the stretch, as Linear writes it (`2026-10-21T05:38:45.862Z`); empty when the walk reached the oldest record |
| `hi` | the newest `updatedAt` the walk saw; not when it last looked |
