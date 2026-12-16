# GitLab: download

The ingest step of a `gitlab` source mirrors GitLab merge requests and
their discussion threads from `gitlab.com/api/v4` into one doltlite raw
store, `<data_root>/<source_id>/ingest/entities.doltlite_db`. The sync —
what is listed, looked at and held, what is owed, the fetch loop,
pruning deleted children — is the one GitHub uses
(`datalib/backend/etl/forge-ingest-common/`), and so is what a failure costs; read
[`../github/INGEST.md`](../github/INGEST.md) §"What is owed" and
§"When part of a sync fails" for them, with `merge_requests:<project>!<iid>`
for the row on an MR and `listing:search <scope>` for a scope. What
differs is below. How to sign in, the options, what is left out, and
each table's columns are on the source's page,
[`docs/user/sources/gitlab.md`](../../../../../docs/user/sources/gitlab.md)
(`datalib-step help gitlab`).

GitLab discussions are natively threaded — each discussion record
already carries its full `notes[]` array — so the store keeps one row
per discussion. The `avatar_url` rewrite the page names is
`src/ingest/canonicalize.rs`.

An MR is listed at the `updated_at` the listing gives, to the
millisecond, and the listing is bounded by whole stamps
(`updated_after`, `updated_before`); GitLab's listing has no cap the
way GitHub's search has. An MR is held with its whole discussion list
in one transaction, so one whose discussions would not list stores
nothing and stays owed, and a seal holds each MR whole or not at all
(`tests/gitlab_tests/streaming.rs`). `max_mrs` is GitHub's `max_prs`: it counts the
MRs fetched, not the ones listed at a stamp the store already holds.

An image an MR's description or notes load is listed as GitHub's are
(`../github/INGEST.md` §"Images in a pull request's bodies"), owned by
the MR. A body
names an upload by a path from the root, `/uploads/<secret>/<file>`,
which GitLab reads under the MR's project, so it is keyed as
`https://gitlab.com/<project>/uploads/<secret>/<file>` and goes on
`gitlab_attachments`. That address answers only a signed-in browser,
and latchkey signs only the API, so the download fetches the upload
from the API's `GET /projects/<project>/uploads/<secret>/<file>`,
signed in as the source's account (`src/ingest/uploads.rs`). The API
sends every upload as `application/octet-stream`, which is why its type
is read from the file name.

## Auth

One latchkey service: `gitlab` (PRIVATE-TOKEN). Latchkey injects the
`PRIVATE-TOKEN` header; this crate doesn't touch credentials.

## Discovery scopes

Each scope in `DEFAULT_SCOPES` (`created_by_me`, `assigned_to_me`,
`reviewer`; a config cannot change them) queries the global `/merge_requests` endpoint with
`scope=<scope>&state=all`, bounded by `updated_after` and
`updated_before` to the stretch that scope has not looked at.
`reviewer` becomes `reviewer_id=<your user id>`, since GitLab has no
reviewer scope.

Incoming review pings are covered by the author / assignee / reviewer
trio. `api.merge_requests` skips discovery: each entry is parsed by
`parse_mr_ref` (`src/ingest/mod.rs`).

## Run it

As for GitHub (its `INGEST.md` §"Run it"), with `datalib-step run
ingest gitlab` and `{"api": {"merge_requests":
["<group>/<project>!<iid>"]}}`.
