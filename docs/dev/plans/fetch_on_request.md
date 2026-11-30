# Fetching one file on request, into the source's own blob store

*Plan (2026-11-30), partly built. Step 2 is built for Slack and
Discord: the `record` scope, `datalib_core::asked_for`, `SizeLimit` in
`etl/web/src/owed_files.rs`, chat-common's `span.file-missing` and
**Fetch this file** in the document's right-click menu. Not built: the
problems grid's item (a skip's problem row names its edge, not its
file), Notion and Google contact photos, and steps 4 and 5. Step 1
was measured (§"Measured"), and it holds step 4 back. Notion's uploads
not yet downloaded are drawn as the same placeholder, not as their
unsigned slot: the first of the ports §"Measured" calls for.
Written to remove at least as many mechanisms as it adds; the table in
§"What goes and what comes" keeps that count.*

*Step 3 is built for email: the guarded fetch moved into
`datalib_remote_fetch`, the one judge into
`app_schema::remote_media::covering`, and email's download lists and
fetches the remote images a row covers (`etl/providers/email/INGEST.md`).
The import of the old CAS waits for step 4, since the proxy and its CAS
stay until then. The fetch half is one helper,
`datalib_etl_web::remote_images`, which a source hands the images it
lists; Notion's embeds are the first port to use it
(`etl/providers/notion/INGEST.md`).*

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

## The design

1. **A person's choice is an allow row.** The `remote_media_allow`
   table already holds them, scoped `url`, `document`, `host` or
   `source`. It gains one scope, `record`: the source id, the raw
   table and the key of one owed record (an over-limit file's edge).
   `datalib-http` stays the only writer.
2. **The ingest reads the allow rows and owes what they cover.** It
   opens the allow store read-only at one commit, as render reads its
   inputs (`doltlite_raw::open_reader`), and declares it in `reads`.
   - `owed_files::over_limit` returns no skip for a record that a
     `record` row covers. The file is still owed, so the same drain
     that fetches every other file fetches it. Once it is held, the
     row no longer does anything.
   - The email ingest finds the remote references in each HTML body
     (`<img src>`, `srcset`, CSS `url()`) and records each one as an
     owed file edge, like Slack's file edges. An edge is fetched once
     an allow row covers it: the URL, the document, the host or the
     source.
3. **The render links what is held.** Email render already rewrites
   `cid:` srcs to part addresses (`rewrite_cid_srcs`). The same pass
   rewrites a held remote src to its `/data/<group>/ingest/blob/<blake3>`
   address. A reference that isn't held becomes a placeholder.
4. **One placeholder for a file the source knows of but does not
   hold.** Every render writes the same element:
   `<span class="file-missing" data-ref="…" data-reason="over_size_limit|remote|…">name — why</span>`.
   The chat-common sanitizer allowlist lets it through. It replaces
   chat-common's "(not yet fetched)", Google Drive's
   "(image not downloaded: …)" and the page's own placeholder for a
   stripped remote reference.
5. **Right-click → "Fetch".** This is offered on the placeholder, on an
   `over_size_limit` row in the problems grid (beside Mute and Unmute),
   and in the document's problems banner. It does two things:
   1. writes the allow row (`POST /api/remote_media/allow`, renamed in
      step 4 below);
   2. opens a sync request rooted at that source's ingest
      (`POST /api/requests`), which runs the ingest and everything
      downstream of it (render, index), not the whole library.

   The placeholder shows the request's progress
   (`http/src/request_progress.rs`) until the render replaces it.

## What goes and what comes

| | mechanism | what replaces it |
|---|---|---|
| **goes** | `GET /api/remote_media`: the server's fetch-and-serve proxy, with its own HTTP client, redirects, timeouts and size cap | the ingest's existing owed-file drain |
| **goes** | the download CAS `system/remote_media/<sha256>`, the `remote_media` table, `GET /api/remote_media/fetched` | the source's own blob store (BLAKE3) |
| **goes** | `POST /api/remote_media/check` and `believed_context`: trusting the page's claim about which document it loads for | the ingest knows which document holds each URL |
| **goes** | the page's rewrite of an allowed reference to the proxy (`proxied`, `RemoteContext` in `ui/src/cards/remoteMedia.ts`) | the render writes the blob address |
| **goes** | three wordings of "this file isn't here" | one placeholder element |
| **comes** | a `record` scope on allow rows, read by `over_limit` | — |
| **comes** | the email ingest owes the remote references in its bodies | — |
| **comes** | the placeholder's "Fetch" item and its sync request | — |
| **moves** | refusing loopback, private and link-local targets: from `http/src/remote_media.rs` into the plain fetch in `etl/web`, for URLs a sender wrote | — |

That is five gone and three added.

## Decisions for the user

1. **What `host` and `source` rows mean now.** Today they load an
   image only when someone opens the email. Under this plan the ingest
   fetches every covered image at the next sync, so a tracking pixel
   tells its sender that every email in scope was opened. Options:
   1. keep both, and say so in the banner ("downloads every image from
      this host at the next sync, and the host sees those requests");
   2. drop them and keep only `url`, `document` and `record`. That
      removes two more mechanisms, but rows people already wrote need
      a forward path (AGENTS.md §"Keep a forward path"), which (1)
      doesn't.

   Recommendation: (1).
2. **`http:` image URLs.** Plain fetch speaks https only, and old
   email images are often plain http. Recommendation: let the remote
   reference fetch take `http:` for a GET of a media type, as the
   proxy does today, and refuse everything else.
3. **Sources other than email.** The proxy loads a remote reference in
   any document, such as a chat's video or a CSS background. Once it
   is gone, only a source whose ingest owes its references can fetch
   them. Step 1 measures which sources' documents hold any. The proxy
   goes only when that count is zero outside email, or those sources
   owe theirs too.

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

So decision 3 is settled: **the proxy cannot go after email alone.**
Notion, Claude Code, Google Drive, Slack and GitHub write remote
references too. Step 4 waits until each of them owes its references
the way step 3 makes email owe its own, or until each such reference
is drawn as a placeholder with nothing to load.

## Steps

Each step is one PR.

1. **Measure.** On a `cp -c` clone of a real root, count each
   source's rendered documents that hold a remote reference, by kind
   (image, media, style). Report the counts only. That decides
   decision 3.
2. **Over-limit attachments.** Add the `record` scope, have
   `over_limit` read it and add the placeholder element, then the
   "Fetch" item on the placeholder and the problems grid. Covers
   Slack, Discord, Notion and contact photos. Nothing is removed yet,
   but the placeholder replaces chat-common's and Google Drive's
   wordings here.
3. **Email remote images into the blob store.** Have the ingest owe
   the references, move the private-address guard into `etl/web`, and
   have render rewrite held srcs beside the `cid:` pass. The ingest's
   `--prepare` copies whatever `system/remote_media/` already holds
   for its own URLs into its blob store, so an image the host has
   since deleted isn't lost (§"Keep a forward path").
4. **Remove the proxy.** Remove `GET /api/remote_media`,
   `/check`, `/fetched`, the `remote_media` table, the page's rewrite
   and `DATALIB_REMOTE_MEDIA_ALLOW_PRIVATE` (the step-side guard takes
   a test override of its own). The allow table and its routes take
   the name of what they now hold: "fetch allow", not "remote media".
   The old CAS directory is deleted by a later release, once every
   email ingest has run step 3's import.
5. **Later, if a whole ingest run is too slow for one file:** a
   request that runs only the drain of what is owed and skips
   listing. The runner can't pass a request's options to a step
   today, so this one adds a mechanism; it is left out of the count
   above.

## Tests

- **Over-limit.** A Slack fixture file over the limit is skipped. After
  a `record` row is written, the next run holds it and the render
  links it. Watch the test fail before the `over_limit` change.
- **Interrupt.** A run stopped halfway through draining allowed files
  leaves the rest owed (`tests/*/interrupt.rs`).
- **Email.** A TNG email with a remote image: no fetch without a row;
  with a `document` row, one fetch into the blob store and a
  `/data/…/blob/<blake3>` src; a second run fetches nothing. A
  reference to `127.0.0.1` is refused.
- **Import.** A root whose old CAS holds an image, set up by calling
  the old route as production does, keeps its bytes after step 3's
  `--prepare`, with the remote host down.
- **e2e.** `remote-images.spec.ts` and `remote-images-load.spec.ts`
  become the placeholder's "Fetch" → sync → image shown.

## Docs that change

`docs/dev/app_stores.md` (the stores `datalib-http` owns),
`docs/dev/security_posture.md` (the proxy and its guard),
`docs/user/rendered_documents.md` (a held remote image is a `/data`
address; the placeholder element), `datalib/backend/etl/chat-common/README.md`
(the sanitizer allowlist), `docs/dev/data_architecture_ingestion.md`
(the owed table gains email's remote references), and the header of
`ui/src/cards/remoteMedia.ts`, or the file itself if nothing is left
in it.
