# GitHub: what becomes what

One document per pull request, in its repository. GitLab's merge requests
are the same shape: both are
[`forge-render-common`](../../forge-render-common/src/lib.rs), and
[`raw.rs`](src/raw.rs) is what is GitHub's own.

## Incrementality

[`organize.rs`](../../forge-render-common/src/organize.rs) is nine
functions, run by
[`etl/organize`](/datalib/backend/etl/organize/README.md), and the four
tables they share:

| function | once for each | makes |
|---|---|---|
| `on` | row of `issue_comments`, `pr_reviews`, `pr_review_comments` | its row of `organize_on` |
| `placed` | row of `pull_requests` | its row of `organize_change_requests` |
| `named` | name of a repository | its row of `organize_containers` |
| `comment` | row of `issue_comments`, `pr_reviews`, `pr_review_comments` | the comment, and its row of `organize_comments` |
| `description` | row of `pull_requests` | the description, where there is one |
| `part` | part of a page a comment is in | "Reviews", "General discussion", "Inline comments", or a thread |
| `change_request` | row of `pull_requests` | the document's own node |
| `container` | repository | the repository |
| `account` | the source | the signed-in user's contact, under "People" |

| table | one row for | what it answers |
|---|---|---|
| `organize_on` | each comment | which pull request it is on, which a comparison of two raw commits finds the page by |
| `organize_change_requests` | each pull request | its uuid, its URL and its repository, which stay as they are when a comment comes |
| `organize_containers` | each name of a repository | what a repository is called |
| `organize_comments` | each comment | which parts a page has |

A new comment builds itself, and the pull request's own node for its
count. A thread's first comment, when it moves, builds its replies.

## The page

1. **The name**, `{title} ({repo}#{num})`, the repository without its
   owner, linking to GitHub; then the state, the author and the branches.
2. **Description**, or `*(no description)*`.
3. **Reviews**, each with its state (`APPROVED`, …). One not submitted has
   no time and comes first.
4. **General discussion**: the issue comments.
5. **Inline comments**, a heading for each `path:line`. A reply is under its
   thread's first comment, at that one's line.

Each list is oldest first, and is there only when something is in it. A
body is as its author wrote it, but for each image it loads, which names
its key in the ingest step's blob store: `…/ref/github_attachments/<url>`
for an upload, `…/ref/github_remote_media/<url>` for any other host.

## Nodes

| node | kind | keyed by |
|---|---|---|
| the pull request (the document) | `GitHub PR` | GitHub's `id` for it, stamped with its `created_at` |
| the repository | `GitHub Repository` | GitHub's `base.repo.id`, which a rename keeps; its name where there is none |
| an issue comment, a review, a review comment | `GitHub PR Comment`, `GitHub Review`, `GitHub Review Comment` | GitHub's `id` for it |
| the description, a list, a thread | `Part` | the pull request's `id` and what the part is |

A pull request is found by `owner/repo#12` and `repo#12` (`Reference`
search terms). A review comment's `in_reply_to_id` is a `ReplyTo` edge.
