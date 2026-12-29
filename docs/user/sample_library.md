# Trying Datalib on a sample library

Every release publishes a library to try the app on before you bring
your own data, beside the binaries on the
[release page](https://github.com/imbue-ai/datalib/releases/latest):
**`pride_and_prejudice_library.zip`**, Elizabeth Bennet's library: her
letters, chats, photographs, walks, GPS tracks, calendar, address book,
Drive and places from September 1811 to January 1813, and Jane Austen's novel
itself. Read in date order, the messages tell the novel from her side. The
[Docker image](docker.md)'s demo is the same library. How it is made:
`examples/pride_and_prejudice/README.md` in Datalib's repository.

## Open it

1. Download it and unzip it anywhere: double-click it in Finder or
   Windows Explorer, or from a terminal:

   ```sh
   curl -LO https://github.com/imbue-ai/datalib/releases/latest/download/pride_and_prejudice_library.zip
   unzip pride_and_prejudice_library.zip
   ```

   That makes one folder, `Pride and Prejudice.datalib/`, which is the
   library.
2. Open the folder:
   - **The desktop app:** double-click it in Finder, or choose it with
     **Open…** on the libraries screen. The first time, the app asks
     whether you trust the library, since a library runs the programs
     its settings name, and lists them. Every command in this one
     starts with `datalib-step` or `datalib-applet`, Datalib's own
     programs. Finder shows a `.datalib`
     folder as one item; Control-click it and choose **Show Package
     Contents** to see the files inside.
   - **The command line:**
     `datalib-http "Pride and Prejudice.datalib"`, which opens it in
     your browser.

Search, the documents, the Library tree, the contacts and the
annotations work at once, with nothing to sync. Search by meaning is
already filled in for its text and its pictures; the first one fetches
the embedding model to embed what you typed (about 310 MB). A search by
words needs nothing.

## What is in it

- Every source's raw store, what it rendered, and the search index with
  its embeddings, as a sync leaves them.
- The record of the sync the release ran (`system/supervisor.sqlite` and
  `system/runs/runs.sqlite`), so Manage and the Dashboard show each
  source's last run and how many items it holds, and the first time you
  press Sync it redoes nothing. Its times are when the release built the
  library.
- Elizabeth's contacts, with her marked as you, and her annotations:
  labels, stars, comments, and an agent's suggestions waiting for a Yes
  or a No.
- `inputs/`: copies of the files the file-reading sources read. The
  config names them relative to the library, so the folder works
  wherever it lands.

Pressing Sync reaches nothing outside the folder. A source that reads
files reads its copy under `inputs/`; WhatsApp, the walks and Google
Drive keep what their raw stores hold, since there is no account behind
them to download from (`common.download = false` in the config).

## An older sample in a newer app

A sample from an older release opens in a newer app: the app brings
every store to its own shape on the first start, as it does a library
you have kept for a while. Each release is tested that way against
`star_trek_tng_demo_library.zip`, the made-up *Star Trek: The Next
Generation* library Datalib's own tests run on, as the releases before
it published it.
