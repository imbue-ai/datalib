# Trying Datalib on a sample library

Every release publishes two libraries to try the app on before you
bring your own data, beside the binaries on the
[release page](https://github.com/imbue-ai/datalib/releases/latest):

- **`star_trek_tng_demo_library.zip`**, the TNG library: made-up data in
  the world of *Star Trek: The Next Generation* that Datalib's own tests
  run on. Picard's mail, chats, calendar, documents, contacts, photos and
  a few sensors, already synced by that release. The
  rest of this page is about it.
- **`pride_and_prejudice_library.zip`**, Elizabeth Bennet's library:
  her letters, chats, photographs, walks, calendar and Drive from
  September 1811 to January 1813, with Jane Austen's novel itself, which
  read in date order tell the novel from her side. It unzips to one
  folder, `Pride and Prejudice.datalib`, which you open the same way. Search by
  meaning is already filled in for its text and its pictures. How it is
  made, and what each source holds: `examples/pride_and_prejudice/README.md`
  in Datalib's repository.

## Open it

1. Download it and unzip it anywhere: double-click it in Finder or
   Windows Explorer, or from a terminal:

   ```sh
   curl -LO https://github.com/imbue-ai/datalib/releases/latest/download/star_trek_tng_demo_library.zip
   unzip star_trek_tng_demo_library.zip
   ```

   That makes one folder, `star_trek_tng_demo_library.datalib/`, which
   is the library.
2. Open the folder:
   - **The desktop app:** double-click it in Finder, or choose it with
     **Open…** on the libraries screen. The first time, the app asks
     before it opens a library it does not list yet, since a library
     runs the programs its settings name. Finder shows a `.datalib`
     folder as one item; Control-click it and choose **Show Package
     Contents** to see the files inside.
   - **The command line:**
     `datalib-http star_trek_tng_demo_library.datalib`, which opens it in
     your browser.

Search, the documents, the Library tree, the contacts and the
annotations work at once, with nothing to sync. A search by meaning
fetches the embedding model the first time (about 310 MB); a search by
words needs nothing.

## What is in it

- Every source's raw store, what it rendered, and the search index, as a
  sync leaves them.
- The record of the sync the release ran (`system/supervisor.sqlite` and
  `system/runs/runs.sqlite`), so Manage and the Dashboard show each
  source's last run and how many items it holds, and the first time you
  press Sync it redoes nothing. Its times are when the release built the
  library.
- Picard's contacts, some linked across sources and many still to link,
  and his annotations: bookmarks, labels inside labels, stars, thumbs,
  comments with a reply, and an agent's suggestions waiting for a Yes
  or a No.
- `inputs/`: copies of the files the file-reading sources read (an
  export, a folder of `.ics` files). The config names them relative to
  the library, so the folder works wherever it lands.

Pressing Sync reaches nothing outside the folder. A source that reads
files reads its copy under `inputs/`; every other source keeps what its
raw store holds, since there is no account behind it to download from
(`common.download = false` in its config).

## An older sample in a newer app

A sample from an older release opens in a newer app: the app brings
every store to its own shape on the first start, as it does a library
you have kept for a while. Each release is tested that way against the
samples of the releases before it.
