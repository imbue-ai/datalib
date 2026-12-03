# Fetching one file on request, into the source's own blob store

*Plan (2026-11-30), revised the same day: a document names a key, and
the blob store says what the key holds. Built under the first design:
the `record` scope and **Fetch this file** for Slack and Discord
(#2150), Notion's placeholder for an upload it does not hold (#2155),
and email's remote images fetched into its own blob store (#2159).
Open under the first design: Notion's remote images (#2162). §"The
design" is the revision; §"What the first design built, and what
becomes of it" says what of #2150, #2159 and #2162 it replaces. Phase
A's first half is built: `refs` in every blob store, filled from the
CAS edge tables, which shared code finds by their shape, at each seal
(the edges that seal changed) and in the `--prepare` pass a new build
runs (all of them, a page at a time), and `GET …/ref/<edge
table>/<ref>`. No source has code of its own for it. Phase A's second
half is built too (#2178): chat-common writes an attachment's key
address, the page asks `POST /api/data/held` and draws a key not held,
with **Fetch this file**, and `fetch_on_request` and `data-ref` are
gone. Beeper, Garmin, WhatsApp and contacts keep their bytes outside a
`CasEdgeRow` table, and Takeout's Chat and Gemini edges key a file by a
name that repeats across chat groups, so those have no keys yet; they
come with phase B. A chat render still loads its bundle, for sizes and
for the "blob store lost it" problem. Phase C's email half is built
(#2180): an email names each remote image by its key on
`email_remote_media`, the page holds back a key on a `*_remote_media`
edge until it is held, and **Load** opens a sync of the source's
ingest; the other sources' remote images went through the proxy
until #2201 (below). Phase B's first half (B1) puts on keys what
already sits in an edge table under a ref of its own: an email's parts
(`email_blobs/<id>/part/<hash>`), Notion's uploads, whose render loads
no bytes and no longer reads `notion_attachments`, and Claude Code's
and Codex's images (`record_blobs`). B2 is what needs the raw store's
shape to change first: Beeper's and WhatsApp's media (no edge table),
Takeout's Chat, Gemini and Maps files and Drive's images (refs that
repeat, or no edge), and every contact photo, CardDAV's, Google's and
Beeper's, whose `Photo` type changes once for all three. B2 goes a
source at a time. Beeper's attachments are first (#2186): rung 2 of its
ladder makes `beeper_media_files` an edge table keyed by the path under
`media/`, and an attachment names that key. WhatsApp's media are next
(#2191): rung 1 of its ladder makes `wa_media_files` an edge table, one
row per path under `Media/`, where it had been one row per hash.
Phase C's rest is #2201: Notion, Claude, ChatGPT, Claude Code and
Codex name a remote image by its key on `<source>_remote_media`, and
one reader, one listing and one fetch serve them all and email
(`datalib/backend/etl/README.md` §"A document's remote media"). GitHub
and GitLab are #2206: an image uploaded to a body is the source's own
file, on `<source>_attachments`, fetched in the download with no allow
row; an image on another host is on `<source>_remote_media`. GitLab's
upload is fetched from the API through latchkey. latchkey signs no
request to `github.com`, so GitHub's is fetched from the signed copy
the API's HTML of the same body names, with nothing but its URL.
Phase E is built too, differently from §"Phases": the proxy's routes
are gone, `/check` stays (the page asks it which keyed images a row
lets load), and a download takes a URL it owes from what the proxy
kept before asking its host, rather than a `--prepare` copying it all.
A source that writes a remote image only by its URL (markdown,
Todoist, Granola, PDF) has it drawn as its host and never loaded. What
is left is phase D, if wanted.*

## The problem

A document can name a file that Datalib knows about but does not hold.
There are two common cases:

1. **An attachment over the source's size limit.** Slack, Discord,
   Notion and Google contact photos skip a file larger than
   `blob_size_limit_bytes`. The file stays owed and is checked against
   the limit again on every run (`owed_files::over_limit`), and the
   skip is an `over_size_limit` warning on the raw record. The only
   way to get one such file is to raise the limit for the whole
   source. The document shows `📎 *[name (not yet fetched)]*`
   (`chat-common/src/render.rs`), which doesn't say why and gives the
   page nothing to click.
2. **A remote image in an email.** The document keeps the sender's
   URL. The page strips the reference, and when a person allows it,
   loads it through `GET /api/remote_media?url=…`. That route fetches
   the image once into a second CAS, `system/remote_media/<sha256>`,
   which `datalib-http` owns. So the bytes live outside the source.
   Anything that reads the document other than the app's viewer (an
   agent, the Python reader, an export) gets the remote URL. And the
   server can't tell which document a URL is in, so it trusts the
   page's claim (`believed_context` in `http/src/remote_media.rs`).

Both cases are one question: a person asks for one file, and where do
its bytes go? This plan gives one answer: **into the blob store of
the source whose document names it, fetched by that source's own
ingest step, because a person's stored choice makes the file owed.**

## The design: a document names a key, the blob store holds the value

Under the first design, a render pointed a document at the bytes
themselves (`/data/<group>/<function>/blob/<blake3>`). So a render had
to run after the fetch, every fetch that landed had to render its
documents again, and a file not yet held had to be drawn as a
placeholder written into the document. The revision adds one level of
indirection, so **the rendered bytes do not change when a fetch lands.**

1. **A document names a key, held or not.** Every reference to a file,
   an attachment or a remote image, is written as an address on our
   backend carrying the source's own name for it:

   ```
   /data/<group>/<function>/ref/<edge table>/<ref>
   ```

   `<edge table>` and `<ref>` are the CAS edge the download keeps for it,
   the ref percent-encoded: `slack_attachments/F0123`,
   `notion_attachments/<slot>`, `email_remote_media/<url>`. A part of a
   stored email is `…/ref/email_blobs/<blob id>/part/<part blake3>`. The
   ref is what the source says is stable: a file id, Notion's slot (its
   link without the signature), an email image's URL as the sender wrote
   it. A signed, expiring link is never a ref.
2. **The blob store maps keys to bytes.** `blobs.sqlite` gains one
   table beside `cas_objects`: `refs (edge, ref, blake3)`. Shared code
   fills it from the store's CAS edge tables, which it finds by the one
   shape `CasEdgeRow` gives them: after every seal, from the edges that
   seal changed, and in the `--prepare` pass a new build runs, from all
   of them. It joins the blob store's contract
   (`datalib/backend/blob_store/README.md`).
3. **The server resolves a key and never fetches.** `GET …/ref/<edge
   table>/<ref>` looks the key up in that step's `blobs.sqlite` and
   answers the bytes, under the same headers as `…/blob/<blake3>`, or
   404 "not held". Nothing a page or a link asks for makes the server
   reach another host.
4. **The viewer draws what is not held.** An image, player or link
   whose key answers "not held" is drawn as "name — not downloaded",
   with **Fetch this file** where the source fetches one file on
   request. The name and size are what the render wrote beside the
   address. So the placeholder is decided when the page is drawn, and
   nothing about it is written into the document.
5. **Fetching is the download's.** A file on the source's own service
   (Slack's files, Notion's uploads, a forge's uploads) is fetched at
   ingest as the source's own account, as every attachment is, held to the size
   limit, which a `record` row lifts for one file. A third party's image
   (an email sender's, a page's embed) can tell its host who read it, so
   the download fetches it only once an allow row covers it, through
   `datalib_remote_fetch`. Either way the bytes land in the source's
   own blob store, and the key starts to resolve.

## What goes and what comes

| | mechanism |
|---|---|
| **goes** | rendering a document again when a fetch lands: the `dolt_diff` branches over edge tables that only see `blake3` move |
| **goes** | the placeholder written into a document: `span.file-missing`, its `data-ref`, `RenderProfile::fetch_on_request` |
| **goes** | a render loading a bundle to turn a ref into a `/blob/<blake3>` address: chat-common's link step, Notion's slot rewrite, email's held-image rewrite |
| **goes** | the server's remote-media proxy, its SHA-256 store and `believed_context` (phase E) |
| **comes** | `refs (edge, ref, blake3)` in `blobs.sqlite`, and its writers |
| **comes** | `GET …/ref/<edge table>/<ref>` |
| **comes** | the viewer drawing a key that is not held |

## What the first design built, and what becomes of it

- **#2150 (Slack and Discord, merged).** The `record` scope,
  `datalib_core::asked_for`, `SizeLimit` and the right-click item stay.
  The placeholder it wrote into documents, and the flag that said which
  sources may fetch, go: the viewer decides both from the key.
- **#2155 (Notion's placeholder, merged).** An upload not held already
  draws nothing remote; under the revision its key is written instead,
  and the viewer draws the placeholder.
- **#2159 (email, merged).** `datalib_remote_fetch`,
  `app_schema::remote_media::covering`, the shared fetch helper, the
  HTML scanner and the listing of an email's images stay. The render's
  rewrite of a held image, and rendering a thread again when one lands,
  go: the render writes the key.
- **#2162 (Notion's embeds, open).** It is rebuilt on the revision
  rather than merged as it is.

## Phases

Each phase is a PR.

- **A. The indirection, for chat sources.** The `refs` table, its
  writers and its backfill; the route; chat-common writing keys; the
  viewer drawing a key not held, with **Fetch this file**. Slack's,
  Discord's and every other chat source's attachments move at once,
  since chat-common renders them all, so every edge table those sources
  keep has its writer and its backfill in this phase.
- **B. Every other render.** Email (its `.eml` and its parts), Notion's
  uploads, Google Drive, Takeout, Facebook, contact photos and the rest
  that link a blob.
- **C. Remote images on keys.** Email and Notion write a third party's
  image as its key; #2159's re-render plumbing goes; #2162 is rebuilt.
  A source's own hosted images are fetched at ingest through latchkey
  (GitHub's attachments, Slack's), so none of them needs an allow row.
- **D. A saved copy of a linked file.** A link (`<a href>`) in an email
  keeps the sender's URL, and a click still goes to the web. The page
  offers **Save a copy** on one link, which writes a `record` allow row
  for its URL. The next download writes an edge for that URL (in
  `email_linked_files`, say) and fetches it through
  `datalib_remote_fetch`, which keeps documents (a PDF, plain text) as
  well as media for this edge. The render writes the link's key beside
  its URL (`data-key`), so the page can offer **Open saved copy** once
  the key is held, and the document's bytes do not change when the copy
  lands. Four rules make it safe and small:
  1. **Only a link a person asked for is fetched.** No allow row covers
     links by host, document or source: an email's links are often
     click trackers or unsubscribe links, and a GET on one counts the
     click or unsubscribes.
  2. **Only a link a person asked for has an edge.** Listing every link
     of every email up front would be about a million rows on one real
     library, nearly all never asked for.
  3. **A saved page is never served as a page.** HTML is kept as text or
     served sandboxed, under the blob store's list of safe types.
  4. **A sign-in page is not a copy.** A link behind a sign-in (a Google
     Doc) answers a sign-in page; the fetch records a problem instead of
     storing it.

  Notion, Slack and GitHub can take the same edge and fetch later.
- **E. The proxy goes.** Each email source's `--prepare` copies what
  `system/remote_media/` holds for its own URLs into its blob store, so
  an image the host has since deleted is not lost; then the route, its
  store and `/check` are removed.

## Measured (step 1)

On one real library, 2026-11-30: rendered documents per source type
whose sections reference a remote image, media element or CSS URL,
counted with `LIKE` over `sections.text` on `cp -c` clones of the
render stores. The counts are upper bounds, since a reference quoted
inside code counts too.

| source type | documents | image | media | style |
|---|---:|---:|---:|---:|
| email (Gmail) | 21,249 | 19,201 | 0 | 0 |
| email (Fastmail) | 25 | 18 | 0 | 0 |
| Notion (two sources) | 62,047 | 846 | 181 | 0 |
| Claude Code | 1,321 | 166 | 8 | 67 |
| Google Drive | 311 | 28 | 0 | 0 |
| Slack (two sources) | 151,006 | 27 | 0 | 0 |
| GitHub | 1,613 | 25 | 0 | 0 |
| Claude, ChatGPT, Codex | 719 | 7 | 0 | 1 |
| Discord, calendars, Garmin, AirVisual, YoLink, Baby Connect, Linear, Takeout, contacts | — | 0 | 0 | 0 |

So **the proxy cannot go after email alone**: Notion, Claude Code and
GitHub write remote references too. Phase C gives each of them keys,
and phase E removes the proxy. The Google Drive and Slack rows are
`LIKE` matches on text that is not an image the page loads (a link, a
code block); a closer read of the same stores found none.

