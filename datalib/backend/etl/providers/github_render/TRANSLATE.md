# GitHub Translate

The render step for a `github` source reads the raw store its `ingest` step
writes and emits **one markdown document per pull request**, plus that
document's `datalib_nodes`. The document and its nodes are built by
`datalib/backend/etl/forge-render-common/`, which GitLab shares; this
crate reads the raw tables into it (`src/render/parse.rs`), mints the ids
(`src/render/ids.rs`) and sets the GitHub `ForgeProfile`
(`src/render/mod.rs`).

## Markdown layout

1. **Front matter** — `provider`, `repo`, `pr_number`, `name`, `title`
   (the name with the owner, which search indexes it under),
   `state`, `author`, `created_at`, `modified_at`, `merged_at`,
   `head_sha`, `base_sha`, `head_ref`, `base_ref`.
2. **Name** — `{title} ({repo}#{num})`, the repository without its
   owner, as the page title, with a ↗ link to
   the PR, then a one-line
   `*{state}* — @{author} — \`{head_ref}\` → \`{base_ref}\``.
3. **Description** — the PR body as-is, or `*(no description)*`.
4. **Reviews** — one block per review, oldest first. The header carries
   the reviewer, the review state (`COMMENTED`, `APPROVED`, …) and a
   `[link]` to `#pullrequestreview-N`. A review with no body is its
   header alone.
5. **General discussion** — issue comments, oldest first, linking to
   `#issuecomment-N`.
6. **Inline comments** — review comments grouped under a
   `` ### `path:line` `` heading, chronological within each thread. A
   reply sits under its thread's first comment's anchor, so a thread
   stays together even if the diff has moved. Each links to
   `#discussion_rN`.

An empty section says so (`*(no reviews)*` and the like). The
description and each comment open with the one message header every
renderer writes (`datalib_etl_render::message::MessageHeader`): who
wrote it, a chip where GitHub names the account and `@user` otherwise,
the review's state and `reply` as tags, the time, and `↗` to it on
GitHub; then its body as its author wrote it, but for each image it
loads, which names its key: `…/ref/github_attachments/<url>` for an
upload, `…/ref/github_remote_media/<url>` for any other host
(`forge-render-common/src/markdown.rs`).

## Nodes

- **The repository** is a place of kind `GitHub Repository`, named by
  its full name and keyed by the id GitHub gives it on the PR's
  `base.repo`, which a rename keeps (its full name where the payload has
  no id). It is emitted once for every repository a stored PR is in
  (render unit `repositories`).
- **The PR** (`GitHub PR`) is the document, in its repository. Its uuid
  is minted by `datalib_id` from GitHub's own `id` for it under the
  source and stamped with the PR's `created_at`. What people call it,
  with the owner and without (`owner/repo#12`, `repo#12`), are
  `Reference` search terms, which `id:` finds it by.
- **The parts of its page GitHub has no record for** are nodes Datalib
  composes in the PR (`datalib_etl_render::parts`), keyed on the PR's
  `id` and what the part is (`ids::part`), so every piece of the page
  is one node's body: a `Part` "Description" whose body is the
  description, where there is one; a `Part` "Reviews", "General
  discussion" and "Inline comments" whose body is that heading; and
  under "Inline comments" a `Part` named `path:line` for each thread.
  The title, the state line and the Description heading are the PR's
  own body, the page's first piece.
- **Each review and comment** sits under its list's part or its
  thread's, in the document's order, with `message_index` counting
  from 0. A review comment's `in_reply_to_id` is a `ReplyTo` edge to
  the comment it answers, not a parent.

`upstream_id` is GitHub's numeric `id`, of the PR, the review or the
comment. A node that will not validate is dropped and
recorded as a problem rather than failing the render.

## Run it

Render runs as a source's `render_markdown` step (`datalib-step`); there
is no standalone binary. To exercise it without a sync:

```sh
bazelisk test //datalib/backend/etl/providers/github_render:github_render_unittests \
    //datalib/backend/etl/providers/github:github_tests
```

`github_tests` holds the incremental-render and playback round-trip
tests.
