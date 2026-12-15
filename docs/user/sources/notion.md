# Notion (`notion`)

## Notion

`type = "notion"` — web API through latchkey (`api`). Mirrors your
workspace's pages, with their comment threads and attachments; database
rows come along as pages.

Notion authenticates with a token from an integration you create at
[notion.so/profile/integrations](https://www.notion.so/profile/integrations).
Make it a **personal access token** if that choice is offered: it acts
as you and sees whatever you can see, so an empty `api` table mirrors
the whole workspace with no starting point. An internal integration
works too but starts with access to nothing — Notion scopes it per
page, so you would open each page you want mirrored, use the **⋯** menu
→ **Connections** → **Connect to**, and pick it (child pages inherit
the access). Either way, copy the secret, which starts `ntn_`.

In the app, choose **Add source** → **Notion**, name the account, open
**Paste a key**, paste the secret and press **Save sign-in**. The form
stores the token and the version header Notion needs together, then
checks the connection and names the person and workspace it reached.

From a terminal: every request also needs a `Notion-Version` header,
and the client deliberately sends neither the token nor the version —
latchkey injects both — so the stored credential must carry the version
too. Set both headers in one `auth set`:

```sh
latchkey auth set notion \
  -H "Authorization: Bearer $(pbpaste)" \
  -H "Notion-Version: 2026-03-11"
```

Omitting the version header gets every request rejected with
`400 missing_version`, and the run then fails loudly rather than
storing nothing. Verify the whole path — token and version — in one
call before running a sync:

```sh
latchkey curl "https://api.notion.com/v1/users/me"
```

A `200` with a JSON user body means you're set. `latchkey auth list`
reports this service's credential as `invalid` even when it works;
only a real request tells you.

To mirror only part of the workspace, list the pages in `api.roots`
(page ids or paste-able URLs); every page linked under them comes
along, and so does a database embedded in one of those pages, with its
rows.

### Limitations

- **By default the copy holds every page the credential can see, database rows included.** With a personal access token that is everything its creator can see in the workspace. With an internal integration it is only the pages someone connected to the integration, and what sits under them. Cause: the Notion API (`POST /v1/search` lists what the credential can see). `api.roots` (default empty, meaning the whole workspace) narrows it to what sits under the named pages and databases, at any depth, including databases inside those pages and their rows, plus the pages a root's own body links or mentions (one hop: not what sits under those, and not what they link).
- **A page that was edited before the last sync, and only became visible to the credential afterwards, is not picked up.** Each sync lists only pages edited at or after the newest edit the store has already looked at. A page shared with the credential late, or moved under a root without being edited, has an older edit time and is skipped. Cause: Datalib's implementation, built on the search's newest-edit-first order. `refresh_window_days` (unset means 0) lists that many days of older edits again on every sync.
- **An edit to a page is seen at the next sync.** A page is fetched again whenever its `last_edited_time` moves. Notion reports edit times to the minute, so every page edited in the same minute as the newest one already seen is listed again too. Cause: the Notion API. Nothing needs changing.
- **A database's new name reaches the copy only when the search lists that database again.** Page titles follow each edit; a database's title is read once and refreshed only when the search returns it. Cause: Datalib's implementation.
- **A page's comments are read again only when the page's own edit time moves.** Whether Notion moves a page's edit time for a new comment has not been measured, so a comment added to a page nobody edits may not reach the copy until the page is next edited. Cause: Datalib's implementation. Nothing in the config changes it.
- **A resolved comment thread disappears from the copy** the next time that page's comments are read. Notion's comment listing (`GET /v1/comments`) returns only unresolved comments, and Datalib deletes the stored comments a complete listing leaves out. Cause: the Notion API, together with Datalib's choice to follow the listing. Nothing changes it.
- **A page deleted in Notion stays in the copy.** A page moved to Notion's trash is marked: its document says "This page is in Notion's trash." A page deleted for good keeps that note; a page deleted without ever being seen in the trash, or no longer shared with the credential, stays as an ordinary page (measured: 9 of 52,726 pages in one store). A page that moves out from under the configured roots, or whose root is taken out of the config, also stays as it was. Cause: the Notion API (search never reports a deletion) and Datalib's implementation (it never deletes a page). `when_deleted_upstream` is not offered.
- **Only the current version of each page is copied.** There is no `since`: every page is copied whatever its age, but only as it is now. Earlier versions exist only as far back as the store's own history of what earlier syncs saw. Cause: the Notion API offers no page history.
- **A page's body is Notion's own markdown, not its blocks.** The block tree is not copied. Some blocks markdown cannot express are kept as links (bookmarks, embeds, tweets); `alias`, `drive` and `ai_block` blocks are lost, with a warning on the page; buttons and breadcrumbs are dropped without a warning. Cause: the Notion API's `GET /v1/pages/{id}/markdown`.
- **A very long page can be cut short.** When Notion leaves parts of a body out as too large, Datalib fetches each part separately, at most 64 per page per sync; past that the rest is missing and the page carries a warning. Cause: the Notion API truncates, and the cap is Datalib's (measured: one page wanted about 1,385 such fetches).
- **A database row that has a body shows only the body, not its properties.** The properties table is drawn only for a page whose body is empty. Of the properties, only title, text, URL, email, phone, number, checkbox, select, status, multi-select, people, date and the created/edited times are drawn; relations, formulas, rollups, files, unique ids and created-by/edited-by are not. All of them are in the raw store's payload. A database's schema (its property definitions and views) is not copied. Cause: Datalib's implementation.
- **Only files in a page's body are downloaded.** A page's cover and icon, and files in a database's files property, are not. A file over 1 GiB is skipped with a warning. `blob_size_limit_bytes` is not read by this source. `attachments` (default `true`) turns file downloads off. Cause: Datalib's implementation.
- **Most page authors are known only by an id.** A personal access token may read only its own user (`GET /v1/users/{id}` answers 403 for anyone else, and `GET /v1/users` is closed to it). A person is named when a people property or a comment names them; otherwise the copy holds the id alone. A user's name, once stored, is never read again, so a rename is not seen. Cause: the Notion API, and Datalib reading a user once.
- **The text a comment was made on is read once.** If that block is later edited, the thread still quotes the old text. Cause: Datalib's implementation.
- **Nothing in the copy says which Notion user the credential belongs to.** Cause: Datalib's implementation (it does not store `GET /v1/users/me`).
- **An internal integration without the "read comments" capability gets no comments.** The sync records one warning and goes on. `comments` (default `true`) turns comments off. Cause: the Notion API.
- **A first sync of a large workspace takes hours.** Notion allows about 3 requests a second (measured). After the listing, each page costs one request for its body and one for its comments, made one at a time. A later sync is usually two requests, one page of search results and the trash listing, plus two per edited page. Cause: the Notion API's rate limit; one request at a time is Datalib's.
- **In roots mode, a database under a root with 10,000 rows or more makes that sync list the whole workspace.** Notion caps a database query at 10,000 results, so the rows past it are found through the search instead, which costs a request per 100 pages of the workspace once. Cause: the Notion API.
- **`max_pages` (unset means no limit) stops the sync after that many pages.** The rest are listed by the next sync. It is a guard against a misconfigured source, not a way to mirror part of a workspace.
- **In the Library tree a level of pages is in A-to-Z order, not Notion's sidebar order.** Cause: Datalib's implementation (the store keeps no position among sibling pages).

### Reading the copy

- One rendered document per page: its title, the path of pages and databases it sits under, then its body; a page with no body (most database rows) shows its properties as a table instead. A page in Notion's trash says so under its title. Grid kind `Notion Page`.
- Each heading in a page body is a node of its own, kind `Heading`, named by its text. It sits under the nearest heading above it with fewer `#`s, or under the page when there is none, so `under:` on a heading finds it and the headings below it. A heading's node holds its text up to the next heading, whatever that heading's level, and a link to it opens the page there. A heading has no date or place of its own. A heading is known by its text, so renaming it makes a new node, and a link to the old one finds nothing. Cause: Datalib's implementation (the store keeps a page's body as Notion's markdown, which names no block).
- One rendered document per comment discussion, separate from its page: the quoted text it was made on, then each comment. Grid kind `Notion Comment Thread` for the thread and `Notion Comment` for each comment.
- The Library tree holds every page under the pages and databases above it. A database, or a page roots mode places and does not mirror, is a place there with no document of its own, shown when a mirrored page is under it.
- No time series and no occurrences.
- The raw store is `<data_root>/<group id>/ingest/entities.doltlite_db`. `pages` holds the page objects (properties included), `page_markdown` the bodies, `comments` the comments, `tree` the title and parent of every page, database and block a page sits under.
- A database row is a `pages` row whose `parent_id` is the database's id; the database's title is its `tree` row (`kind = 'database'`). A page's title is not a column of `pages`; read it from `tree.title` or from the payload's `title`-typed property.
- A discussion is every `comments` row with the same `discussion_id`; `page_id` is the page it was collected for, and `parent_id` the block it hangs off when `parent_type = 'block_id'`.
- There is no "me": the store does not record which user the credential belongs to.

## The raw store

Notion is read through its REST API at `Notion-Version: 2026-03-11`.
`pages.payload` is the page object from `POST /v1/search` or
`GET /v1/pages/{id}`, properties included. `comments.payload` is one
comment from `GET /v1/comments`. `users.payload` is a user from
`GET /v1/users/{id}`, or the user object a people property carried.
A page's body is not a payload: it is the text of
`GET /v1/pages/{id}/markdown` (Notion's own "enhanced" markdown, with
tags such as `<callout>`, `<columns>`, `<details>` and `<table>`), in
`page_markdown.markdown`. Every Notion file link in a stored body has
had its signature removed (`https://…/file.pdf` without its
`X-Amz-…` query), since Notion signs links afresh on every fetch; that
unsigned link is also the attachment's `name`. `pages.payload` is not
rewritten, so a cover or icon Notion hosts there is a signed link that
has long expired.

**Which id is which.** Every Notion id is a dashed uuid.

| you have | it is in the mirror as |
|---|---|
| a page id (the 32 hex digits at the end of a page's link) | `pages.id`, `page_markdown.id`, `page_comments_listings.id`, `tree.id`, `listed_pages.id`; `page_id` on `comments` and `comment_anchors`, `owner_id` on `notion_attachments` |
| a database id | `tree.id` where `kind = 'database'`; `pages.parent_id` of its rows |
| a data source id | not a column: a row's `payload ->> '$.parent.data_source_id'` |
| a block id | `tree.id` where `kind = 'block'` (a toggle or column a page sits in); `comments.parent_id` where `parent_type = 'block_id'`; `comment_anchors.id` |
| a discussion id | `comments.discussion_id` |
| a comment id | `comments.id` |
| a user id | `users.id`; `$.created_by.id` and `$.last_edited_by.id` in a page's or a comment's payload |
| a file in a page's body | `notion_attachments.name` (its unsigned link); the row's `id` is `<page id>#<ref_id>` |

**"Me".** The store does not record which user the credential belongs
to.

Pages with their titles and where they sit:

```sql
SELECT p.id, t.title, p.parent_type, p.parent_id, p.last_edited_time, p.url, p.in_trash
  FROM pages p LEFT JOIN tree t ON t.id = p.id
 WHERE p.payload IS NOT NULL
 ORDER BY p.last_edited_time DESC;
```

The rows of one database, by its title:

```sql
SELECT p.id, t.title
  FROM pages p
  JOIN tree d ON d.id = p.parent_id AND d.kind = 'database'
  LEFT JOIN tree t ON t.id = p.id
 WHERE d.title = 'Crew manifest';
```

A row's properties, with their types:

```sql
SELECT pr.key AS property, json_extract(pr.value, '$.type') AS type, json(pr.value) AS value
  FROM pages p, json_each(p.payload, '$.properties') pr
 WHERE p.id = :page_id;
```

A page's discussions, in order:

```sql
SELECT c.discussion_id, c.created_time,
       json_extract(c.payload, '$.display_name.resolved_name') AS author,
       (SELECT group_concat(json_extract(r.value, '$.plain_text'), '')
          FROM json_each(c.payload, '$.rich_text') r) AS said,
       a.plain_text AS on_text
  FROM comments c
  LEFT JOIN comment_anchors a ON a.id = c.parent_id AND c.parent_type = 'block_id'
 WHERE c.page_id = :page_id
 ORDER BY c.discussion_id, c.created_time;
```

**A page's body can have holes.** Where Notion left part of a body out,
the body holds a marker such as `<unknown url="…#<block id>"/>`, and
`page_markdown.unresolved_block_ids` lists the ids still missing.
Datalib fills what it can in place; read `unresolved_block_ids` as well
as the text, since an id can be listed with no marker in the body.

**The trash.** `pages.in_trash` is whether Notion's trash holds the page
now, as the last complete trash listing found. The payload's `in_trash`
is the page as Notion last returned it. They differ for a page deleted
for good: `in_trash` is 0 and the payload says `true`.

**A `pages` row with a NULL `payload`** is a page whose object never
arrived: the row exists to carry its sidecar's error. A `users`,
`tree` or `comment_anchors` row with only its id is one Notion
answered 403 or 404 for; it is kept so it is not asked for again.

**Versions.** `pages_bookkeeping.held_version` is the page's
`last_edited_time`. `page_markdown_bookkeeping.held_version` and
`page_comments_listings_bookkeeping.held_version` are the page's
`last_edited_time` the body and the comments were read for. The other
sidecars hold no version: their record is read once.

Nothing is set aside in `volatile_payload` for this source.

### Is the copy complete?

1. **Problems.** Under these keys something is missing or stale:

   - `pages:<id>`: a page object that did not fetch (roots mode), or a
     page in the trash that did not answer when asked (a warning);
   - `page_markdown:<id>`: a body that did not fetch (an error), or one
     stored with something lost: too many holes, a block Notion will not
     show (a warning);
   - `page_comments_listings:<id>`: a page's comments that did not list;
   - `notion_attachments:<page id>#<ref_id>`: a file that did not
     download, or one over 1 GiB (a warning);
   - `comment_anchors:<id>`, `tree:<id>`, `users:<id>`: a commented
     block, a parent, or a user that did not fetch;
   - `listing:search`, `listing:roots`, `listing:trash`: a listing cut
     short; `listing:comments` (a warning): the credential may not read
     comments;
   - `phase:rate_limit`, `phase:credential`: the sync stopped early and
     the rest is owed; `phase:<table>`: one loop gave up after 25
     failures in a row;
   - `config:roots:<value>`: a configured root Notion has not got or
     will not show.

   ```sql
   SELECT scope_key, severity, reason, sample FROM problems ORDER BY severity, scope_key;
   ```

2. **Is the listing whole?** One `coverage` span starting at `''`:

   ```sql
   SELECT scope, lo, hi FROM coverage ORDER BY scope, lo;
   ```

3. **What is still owed.** Every loop keeps what it holds in its
   sidecar, so what is owed is a query:

   ```sql
   -- bodies not held at the page's edit time
   SELECT count(*) AS bodies_owed FROM pages p
     LEFT JOIN page_markdown_bookkeeping b ON b.id = p.id
    WHERE p.payload IS NOT NULL
      AND (b.fetched_at_utc IS NULL OR b.held_version IS NOT p.last_edited_time);

   -- comment listings not held at the page's edit time (when `comments` is on)
   SELECT count(*) AS comment_listings_owed FROM pages p
     LEFT JOIN page_comments_listings_bookkeeping b ON b.id = p.id
    WHERE p.payload IS NOT NULL
      AND (b.fetched_at_utc IS NULL OR b.held_version IS NOT p.last_edited_time);

   -- files with no bytes yet (when `attachments` is on)
   SELECT count(*) AS files_owed FROM notion_attachments a
     LEFT JOIN notion_attachments_bookkeeping b ON b.id = a.id
    WHERE b.fetched_at_utc IS NULL;

   -- parents a page sits under that are not placed yet
   SELECT count(DISTINCT t.parent_id) AS parents_owed FROM tree t
     LEFT JOIN tree_bookkeeping b ON b.id = t.parent_id
    WHERE t.parent_type IN ('page_id', 'block_id', 'data_source_id', 'database_id')
      AND t.parent_id IS NOT NULL AND b.fetched_at_utc IS NULL;
   ```

   In roots mode, a page already mirrored whose listed stamp has moved
   is owed its object:

   ```sql
   SELECT l.id FROM listed_pages l
     JOIN tree t ON t.id = l.id AND t.kind = 'page'
     LEFT JOIN pages_bookkeeping b ON b.id = l.id
    WHERE b.fetched_at_utc IS NULL OR b.held_version IS NOT l.version;
   ```

   A page under a root not yet mirrored at all is in `listed_pages`
   with no object held. So, until a run has placed its parents, is a
   page the search listed from elsewhere in the workspace; telling the
   two apart takes walking `tree` up to a root.

4. **The last run.** The newest `sync_runs` row's `status`: `ok` when it
   ran to its end (what failed along the way is in `problems`);
   `partial` when it stopped early.

   ```sql
   SELECT started_at_utc, status, summary FROM sync_runs ORDER BY run_id DESC LIMIT 1;
   ```

   None of this shows a page that became visible to the credential with
   an old edit time (see Limitations), or a comment on a page whose edit
   time did not move.

### `pages`

One row per page the store mirrors, database rows included.

| column | what it holds |
|---|---|
| `id` | the page id |
| `parent_type` | Notion's parent type: `workspace`, `page_id`, `block_id`, `database_id` or `data_source_id` |
| `parent_id` | the parent's id: a page, a block, or for a database row its database (not its data source); `workspace` for a page at the top |
| `in_trash` | 1 while Notion's trash holds the page, as the last complete trash listing found |
| `created_time` | Notion's `created_time` |
| `last_edited_time` | Notion's `last_edited_time`, to the minute |
| `url` | the page's link on notion.so |
| `payload` | the page object, properties included (JSONB); NULL for a page whose object never arrived |

### `page_markdown`

One row per page whose body has been read.

| column | what it holds |
|---|---|
| `id` | the page id |
| `markdown` | the body as Notion's markdown, file links unsigned; empty for a page with no body |
| `truncated` | 1 if Notion's answer said it was truncated |
| `unresolved_block_ids` | a JSON array of the block ids still missing from the body; NULL when none |

### `page_comments_listings`

One row per page whose comments have been listed. The row is only the
id; the version it was listed at is in its sidecar.

| column | what it holds |
|---|---|
| `id` | the page id |

### `comments`

One row per comment. A page's listing returns every discussion on it,
those on blocks inside it included; a comment the listing no longer
returns (resolved, or deleted) is deleted here.

| column | what it holds |
|---|---|
| `id` | the comment id |
| `discussion_id` | the thread it belongs to |
| `parent_type` | `page_id` or `block_id` |
| `parent_id` | the page or block it hangs off |
| `page_id` | the page it was listed for |
| `created_time` | Notion's `created_time` |
| `last_edited_time` | Notion's `last_edited_time` |
| `payload` | the comment object: `rich_text`, `created_by`, `display_name` and more (JSONB) |

### `comment_anchors`

One row per block a comment hangs off, read once.

| column | what it holds |
|---|---|
| `id` | the block id |
| `page_id` | a page that block's comments were listed for |
| `block_type` | the block's Notion type; NULL for a block Notion no longer has |
| `plain_text` | the block's text as it was when read; NULL for a block Notion no longer has |

### `users`

One row per user a page, a people property or a comment names, read once.

| column | what it holds |
|---|---|
| `id` | the user id |
| `name` | their name: from the user object, a people property, or a comment's `display_name`; NULL when nothing named them |
| `payload` | the user object (JSONB); NULL when Notion would not show it and no people property carried it |

### `account`

Who the token acts as: `payload` is `GET /v1/users/me`'s answer, as the
last run heard it, and `id` is that bot user's id. For a personal access
token the bot is owned by a person, `$.bot.owner.user`, who is the
account; an internal integration's is owned by the workspace.

### `tree`

One row per page, database and block a page sits under, and per page
itself. It is what the path above a page and the Library tree's pages
and databases are built from.

| column | what it holds |
|---|---|
| `id` | the page, database or block id |
| `kind` | `page` (mirrored here), `unmirrored_page` (seen in roots mode, not mirrored), `database` or `block` |
| `title` | the page's or database's title; NULL for a block |
| `parent_type` | as in `pages.parent_type` |
| `parent_id` | as in `pages.parent_id` |
| `created_time` | Notion's `created_time` |

### `listed_pages`

Roots mode only: each page under a root, each page the store holds,
and each page whose parents a run has not finished placing, at the edit
time the walk down or the search listed it at. A page under a root is
owed its object when it is not held at this stamp. A page the search
listed from elsewhere in the workspace is deleted at the end of the run,
with its `tree` row.

| column | what it holds |
|---|---|
| `id` | the page id |
| `version` | the `last_edited_time` it was listed at |

### `notion_attachments`

One row per file a page's body links, pointing at its bytes in `blobs.sqlite`.

| column | what it holds |
|---|---|
| `id` | `<page id>#<ref_id>` |
| `owner_id` | the page whose body links it |
| `name` | the file's unsigned link, as it appears in the stored body |
| `blake3` | the bytes' hash in `blobs.sqlite`; NULL until they are fetched |

### `notion_remote_media`

Each image, video or background a page's body loads from another host
(an upload is a `notion_attachments` row instead), and its copy in
`blobs.sqlite` once a person let it load. An image nobody let load stays here
without bytes and is never fetched.

| column | what it holds |
|---|---|
| `id` | `<page id>#<url>` |
| `owner_id` | the page whose body loads it |
| `name` | the URL as it is fetched: absolute, its `&amp;`-style references decoded, its `#fragment` gone |
| `blake3` | the `cas_objects.blake3` holding the copy; NULL until a person lets it load and a run fetches it |

### `coverage`

The stretch of edit times the search has read whole. One span from
`lo = ''` up to the newest edit seen means the whole workspace has been
listed; more than one span, or none starting at `''`, means a listing
was cut short and the next sync reads the gap.

| column | what it holds |
|---|---|
| `scope` | `search` with no roots configured, `roots` with roots |
| `lo` | the oldest edit time the span reaches, as Notion writes it (`2026-09-01T00:00:00.000Z`); `''` for the beginning of the workspace |
| `hi` | the newest edit time the span reaches |
