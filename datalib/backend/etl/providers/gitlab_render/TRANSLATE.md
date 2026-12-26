# GitLab: what becomes what

One document per merge request, in its project: the functions, the tables
and the page are [GitHub's](../github_render/TRANSLATE.md), over
`merge_requests` and `discussions`. [`raw.rs`](src/raw.rs) is what is
GitLab's own:

- **A row of `discussions` is several comments**, its notes. Each after the
  first is a reply to it. `system: true` notes, which are label changes and
  the like, are left out.
- **There are no reviews.** A note with a place in the diff (`new_path`,
  else `old_path`), in a discussion that is not an `individual_note`, is an
  inline comment; every other is general discussion.
- **The name** is `{title} ({project}!{iid})`, the project without its group.
- **Images** are on the edges `gitlab_attachments` and
  `gitlab_remote_media`. A path from the root is read under the project.

| node | kind | keyed by |
|---|---|---|
| the merge request (the document) | `GitLab MR` | GitLab's `id` for it, stamped with its `created_at` |
| the project | `GitLab Project` | its `project_id`, which a rename or a move keeps |
| a note | `GitLab Discussion Note` or `GitLab Inline Note` | GitLab's `id` for it |
| the description, a list, a thread | `Part` | the merge request's `id` and what the part is |
