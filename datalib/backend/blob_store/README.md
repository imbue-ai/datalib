# The blob store

A step that keeps attachment bytes, or people's photos, keeps them in
one file in its own tree, its **blob store**. The server hands those bytes to a page when
someone opens it, without knowing anything else about the step that
wrote them: not its other tables, not which kind of source it is. What
it does know is this file's shape, and this crate is the one place
that shape is written down. The download side writes through it
(`datalib_etl::blob_cas`), and `datalib-http` reads through it.

## The contract

- **Where:** `<data root>/<group>/<function>/blobs.sqlite`. It is a
  plain SQLite file, not a doltlite one, and only the step whose tree
  it is in writes it.
- **Its shape:** the store records which build wrote it and what shape
  it is in, in `_datalib_meta`, like every other store
  (`datalib/backend/store_meta/README.md`), and a reader opens it only
  when that shape is this build's ([`shape`](src/lib.rs),
  [`open_reader`](src/lib.rs)). One in any other shape, or recording
  none, is refused naming its step, whose run brings it up to date: the
  server answers such an address with an error, and a render with that
  step to run. [`make`](src/lib.rs) creates the tables and records the
  shape in one transaction; a step not written in Rust records the rows
  `make` writes.
- **What:** one table, `cas_objects (blake3, size_bytes, content_type,
  bytes)` ([`CAS_OBJECTS_DDL`](src/lib.rs)). Each row is filed under
  the blake3 hash of its bytes, in lowercase hex, and never changes
  once written. The same bytes arriving twice are kept once.
- **The address:** `/data/<group>/<function>/blob/<blake3>`
  ([`address`](src/lib.rs)). A page links an attachment or a photo by
  it, and `datalib-http` answers it with the row's bytes and type.
- **A part of a stored email:**
  `/data/<group>/<function>/blob/<blake3>/part/<part blake3>`
  ([`part_address`](src/lib.rs)), or after the email's key
  ([`ref_part_address`](src/lib.rs)), names one MIME part of the email
  stored under `<blake3>`: the part whose *decoded* bytes (after base64
  or quoted-printable, and for text, as UTF-8) hash to `<part blake3>`.
  The answer is those bytes, typed as the email types the part, with
  `; charset=utf-8` on text. A row is an email when it is stored as
  `message/rfc822`, or stored with no type and reads as a message with
  headers; a row typed as anything else is never taken apart. Only the
  email's own parts are looked at, not those of an email attached to it,
  which is itself one such part ([`part_of`](src/lib.rs), which says
  why it found none: the row is not a message, or no part has that
  hash). So a step that keeps whole emails gets each
  attachment served without storing it twice. Reading MIME is knowledge
  of a format, not of a source.

- **Keys:** a second table, `refs (edge, ref, blake3)`
  ([`REFS_DDL`](src/lib.rs)), names what each key holds. A key is how a
  document names a file whether or not its bytes are held: the edge
  table the download keeps it under, and the ref it gives it there (a
  file id, Notion's slot, a remote image's URL). Its address is
  `/data/<group>/<function>/ref/<edge>/<ref>`, the ref percent-encoded
  into one segment ([`ref_address`](src/lib.rs)), and `…/part/<part
  blake3>` after it names a part of the message it holds. Datalib's own
  downloads fill the table from their CAS edge tables, which shared code
  finds by the one shape `CasEdgeRow` gives them
  (`datalib_etl::blob_cas::edges_of`): after every seal, from the edges
  that seal changed, and in the `--prepare` pass that brings a store to a
  new build, from all of them (`sync_refs`). No source lists its own. A
  key whose bytes are replaced under the same ref takes the new hash.
  The pass over all of them also drops each key no row of its edge names
  any more, as when a migration renamed the ref, so an old name stops
  answering the bytes it held; a key of an edge table the store does
  not have is left alone.
  Bytes leave the table only when their download says nothing needs
  them: the edge row is gone and the store can make the bytes again (an
  mbox `.eml` stored with Gmail's labels header). Then the key goes after
  the next seal, and its bytes with it unless another key holds them
  (`datalib_etl::blob_cas::forget`).
  An edge that keys a third party's file by the URL it is fetched from
  (an image a document loads from another host) is named
  `<source>_remote_media`
  ([`REMOTE_EDGE_SUFFIX`](src/lib.rs)): loading one tells its host who
  read the document, so a page holds it back until a person lets the
  source's download fetch it, rather than offering **Fetch this file**.

A step written by anyone, in any language, that keeps a file of this
shape in its tree has its attachments served with no change to
Datalib.

## What the server does with an address

`datalib-http` checks that `<group>` is one of the config's groups,
that `<function>` is a plain directory name, that what follows `blob/`
is a hash or a hash, `/part/` and a hash, and that each hash is 64
lowercase hex digits, then reads the row (and the part). The step itself need not be
in the config: a render-only source's pages link the blob store in an
`ingest` tree no step of the config writes. It never reads a file from
the data root by the path it was given: the root also holds
`system/api-token`. An unknown group, a missing store, a missing row, a
row that is not an email and a part the email does not have are all
"not found".

For a key, the server checks that the edge is lowercase letters, digits
and `_`, takes the rest of the path as the ref, less a trailing
`/part/<hash>`, and reads `refs`. A key that holds nothing yet is "not
found", and the server never fetches anything to answer it: the bytes
come only from the step's own download. `POST /api/data/held` takes the
key addresses a page found in a body and answers the ones that hold
bytes, reading each step's store once (`held_refs`); it reads an address
back only in the exact spelling `ref_address` writes
(`parse_ref_address`). A page draws a key that is not held as a file not
downloaded yet.

A row never changes, so the answer tells the browser to keep it. A
key's answer is asked again every time (`no-cache`, and `no-store` while
it is not found), since its bytes can land, or be replaced, at any
moment. Every
answer is sent with a sandbox policy that runs no script, whatever type
the row names, so an attachment cannot run in the app's own origin;
the one exception is a PDF, whose viewer the sandbox would turn off and
which runs in an origin of its own. The answer keeps the row's type
only when it is one type a browser shows rather than runs (an image,
audio, video, PDF, JSON, HTML or plain text); anything else, a comma
list included, is sent as `application/octet-stream`, which no page
loads as script. For a part, the part's own type decides this. The
rule is `set_data_headers` in `http/src/embed.rs`; the applet proxy
answers the same way.
