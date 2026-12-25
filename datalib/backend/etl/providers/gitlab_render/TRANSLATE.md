# GitLab Translate

The render step for a `gitlab` source reads the raw store its `ingest` step
writes and emits **one markdown document per merge request**, plus that
document's `datalib_nodes`. The document and its nodes are the shared forge
shape GitHub uses, described in
[`../github_render/TRANSLATE.md`](../github_render/TRANSLATE.md); this
crate reads the raw tables into it (`src/render/parse.rs`) and sets the
GitLab `ForgeProfile` (`src/render/mod.rs`). What differs:

- **Front matter** names the MR `project` and `mr_iid`, and its refs
  `source_branch` and `target_branch`.
- **Name** is `{title} ({project}!{iid})`, the project without its group.
- **No Reviews section.** Each discussion is unrolled into its notes.
  A note with a diff position (`new_path`, else `old_path`) in a
  discussion that is not an `individual_note` goes under **Inline
  comments**, grouped by `(path, line)`; every other note is **General
  discussion**. Every note after a discussion's first is shown as a
  reply to it. Permalinks are `{mr.web_url}#note_{id}`.
- **Images** name their keys on `gitlab_attachments` and
  `gitlab_remote_media`, a path from the root read under the MR's
  project.
- **`system: true` notes are dropped** — label changes, draft toggles
  and the like are GitLab's audit log, not conversation.
- **Nodes**: the MR is a `GitLab MR`; a note is a
  `GitLab Discussion Note` or a `GitLab Inline Note`. The parts of the
  page are the same `Part` nodes, from `ids::part`, with no "Reviews",
  and the title, the state line and the Description heading are the
  MR's own body.
- **The project** is the place, of kind `GitLab Project`, named by its
  full path, keyed by the MR's `project_id`,
  which a rename or a move keeps, emitted once for every project a stored MR is
  in (render unit `repositories`). A note after a discussion's first is a
  `ReplyTo` edge to that first note.

## Tests

```sh
bazelisk test //datalib/backend/etl/providers/gitlab_render:gitlab_render_unittests \
    //datalib/backend/etl/providers/gitlab:gitlab_tests
```
