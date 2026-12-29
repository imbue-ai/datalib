# Keeping what you deleted upstream

By default a sync copies deletions: a conversation you delete on
claude.ai disappears from your Datalib copy on the next sync, and
stays only in the store's doltlite history. A source that offers `when_deleted_upstream` lets you choose
the other way:

```toml fragment
[steps.params]
when_deleted_upstream = "keep_local_copy"   # default: "delete_local_copy"
```

With `"keep_local_copy"` the copy here stays as it was last fetched after
the original is deleted upstream. Check the copy before deleting anything
upstream: open a few long conversations in the app, with their attachments.

For a source that reads a folder on this computer, "upstream" is the
folder: the question is what becomes of a file you delete from it.

## Why someone wants this

A person may delete their conversations from claude.ai or chatgpt.com,
so that a company that is later sold or goes bankrupt does not hold
them, once they trust their local copy. With the default, the next sync
would delete that copy too. Once a record is gone upstream the local
copy is the only one and cannot be fetched again, so a change here that
deletes a kept record loses it for good.

## What it covers

- **A record upstream no longer lists stays.** That is a conversation a
  complete listing leaves out, one a newer export no longer holds, or a
  file a complete scan of its folder did not find.
  The run's summary counts them every run (`kept_deleted_upstream=N`),
  and the log has a `kept_deleted_upstream` line naming the collection.
- **An edit upstream still replaces the copy.** A conversation that is
  still there but changed is fetched again and written over the old
  copy, as always; the old version is in the store's history.
- **Bookkeeping with nothing in it still goes.** Claude's stubs (a
  conversation every fetch of which failed, so we hold no content) are
  deleted when no listing names them, whatever this says.
- **Turning it back to `"delete_local_copy"`** deletes, on the next
  complete listing, everything that was kept.

- **A file that only moved is not a deleted one.** While the same bytes are
  in the folder under another path, the old path is not kept. A file that
  was moved and edited between two syncs is kept at its old path.

## Which sources offer it

| source | what `"keep_local_copy"` keeps | is it marked |
|---|---|---|
| `claude`, `chatgpt` (`api` and `export`) | the conversation, as last fetched | no |
| `markdown` | the note and its images, which the store holds anyway | yes |
| `pdf`, `gpx` | the document, from a copy of the file | yes |
| `media` | what was recorded about the file: tags, sizes, hashes | in its store only: media makes no nodes |

Any other source refuses the key at load, so it cannot be set somewhere it
would be silently ignored.

**`pdf` and `gpx` copy every file in the folder while this is on**, into the
blob store beside the raw store, since a file can be kept only if it was
copied while it was there. So a file deleted before the setting was turned on
is not kept, and the library grows by the size of the folder. **`media` never
copies a file**: a deleted song or photo is gone, and what stays is its
record.

## How a kept one is marked

A node made from a file that is gone has `deleted_upstream_at_utc`, when a
scan first found it gone. It is struck through in a search's List and Table,
its page says so at the top, and a search finds it as before;
`deleted_upstream:*` finds those alone, and `-deleted_upstream:*` leaves
them out ([`searching.md`](../user/searching.md)). In the Table the column
is **Deleted at source**, hidden until you show it.

In the raw store each source has a `<source>_deleted_files` table: one row
for each file that is gone and kept, with when it was found gone.

## Adding it to another source

A source that reads a folder takes its scan from
[`etl/files`](../../datalib/backend/etl/files/README.md) §"When a file is
deleted", which has this choice in it. For the rest:

1. Add `when_deleted_upstream: WhenDeletedUpstream` (from
   `datalib_source_common`, `#[serde(default)]`) to the provider's
   config struct, and carry it to the download.
2. Where the download deletes what upstream stopped listing, call
   `datalib_etl::prune::follow_deletions_in_tx` instead of
   `prune_scope_in_tx`. It returns what it `deleted` (delete those
   records' edges, as after `prune_scope_in_tx`) and what it `kept`
   (count them in the run summary and pass the count to
   `prune::record_kept`).
3. Add a test that a record upstream drops is kept, and that switching
   back deletes it.
4. Name the source in the list above, and offer the choice in its
   wizard entry (`datalib/ui/src/config/catalog.ts`).
