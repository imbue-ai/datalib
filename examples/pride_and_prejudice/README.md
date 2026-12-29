# Pride and Prejudice: Elizabeth Bennet's library

A made-up Datalib library, as if Elizabeth Bennet had kept one from
September 1811 to January 1813: her letters as email, her family's
WhatsApp group, her texts with Jane, her photographs, her walks, her
GPS tracks, her calendar, her address book, her Google Drive, and her Google Maps
reviews, starred places and a list, along with Jane Austen's novel
itself as Markdown. Every name, place and turn of the plot is Austen's (1813,
public domain). The phones, the addresses (all ending `.example`) and
the numbers (Ofcom's drama range, +44 7700 900xxx) are made up.

Read in time order, the messages tell the novel from Elizabeth's side.
In the app, search with no words and sort by date, oldest first. In
the library, Elizabeth has curated it the way a person would. Her contacts
app holds every person with their face, under every address, number and
name a source knows them by, the person Photos has their face tagged as
included, so `with:contact:<id>` finds someone wherever they are. Some are
labelled *Family*, and two *Not to be believed*. Each message is filed under a
label for its chapter of the novel (*Pride and Prejudice ▸ Volume II ▸
Chapter 35: …*), which also files that chapter's heading in the novel.
She has starred, rated and commented on things. An agent has made
suggestions; she confirmed some and left others waiting. And she keeps a
few labels of bookmarks under *Annotations › Bookmarks*.

## Build it and open it

```bash
bazelisk build //examples/pride_and_prejudice:library
```

This writes `bazel-bin/examples/pride_and_prejudice/pride_and_prejudice_library.zip`.
Unzip it and open the `Pride and Prejudice.datalib` folder with the app. Its
config names nothing outside the folder. It opens as synced: each source
shows its last run and how many items it holds, because the zip carries
the record of a sync the build ran (`system/supervisor.sqlite` and
`system/runs/runs.sqlite`). That record's times are when the library was
built, not the story's, and its log names the temporary folder the build
synced in. A person's first sync redoes nothing.

```bash
bazelisk test //examples/pride_and_prejudice:library_test
```

The library opens with that record, and syncs as a person's would,
redoing nothing. This is `//tests/fixtures:library_sync_test.py`, the test the
TNG libraries run.

```bash
bazelisk test //examples/pride_and_prejudice:library_search_test
```

The library answers the searches a person would type into it
(`library_search_test.py`): who is in a photograph, everything with Jane,
what happened near Brighton, the emotionally intense moments with Mr.
Darcy. It also checks that each contact reaches every source that names
them, and that every person in a photograph has a box on their face. A
search that should work goes in its `SEARCHES`, with what the story says
it has to find.

How *well* search finds things, rather than whether, is scored over 200
questions in [`search_quality/`](search_quality/README.md).

The build is two actions:

1. `:library_unembedded` writes the story's input files
   (`make_inputs.py`), syncs them with the real `datalib-pipeline` and
   `datalib-step` (`build_library.py`), and curates the result through
   the contacts and Annotations applets' routes (`curate.py`). The index
   is then brought up to date with the contacts (`resolve_names`), and it
   cuts every document into chunks, as each source's `embed` step would.
2. `:library` files the vectors of those chunks and of the library's
   pictures into its inference cache, syncs the library once with the
   shipped binaries and keeps the record of that sync, and zips the
   library (`pack_library.py`). The sync runs every step, and each finds
   nothing new.

**The build embeds nothing.** Its inputs change on every build of the
step program, and a build whose cache has never seen it, such as a
release's, would otherwise spend about 25 minutes of a laptop's CPU on
the chunks. So both kinds of vector are checked in, each file's first
line naming the model that made them:

- **The chunks'**, in `text_vectors.tsv`, filed by `cache_vectors`
  (`text_vectors.py`). The build fails when the model has changed, or
  when a chunk has no vector there or a vector names no chunk.
- **The pictures'**, in `picture_vectors.tsv`: the photographs, the
  pictures in the chats and in Mr. Darcy's letter, and every picture in
  the `making_of` note, each source with an `embed_images` step. They
  are filed through the `embed_images` step's own code
  (`picture_vectors.py`), and the build fails when a picture has no
  vector there.

After a change to the story, to how a document renders or is cut into
chunks, or to a picture, rewrite the file the build names:

```bash
bazelisk run //examples/pride_and_prejudice:text_vectors.update
bazelisk run //examples/pride_and_prejudice:picture_vectors.update
```

The text update embeds every chunk with `:vectors`, which Bazel runs
again only when a chunk's text or the model changes. Two manual tests
embed again and compare with the files, within a cosine of 0.999:
`:text_vectors_test` and `:picture_vectors_test`.

The picture in the Pemberley guide is not searched by meaning: the
`embed_images` step does not read a Google Doc's pictures.

## The sources

| id | name in the app | type | what it holds |
|---|---|---|---|
| `letters` | Letters | email (Google Takeout mbox) | letters, threaded by subject; Mr. Darcy's letter carries a picture |
| `whatsapp` | WhatsApp | WhatsApp backup | the Longbourn family group, and Elizabeth's chats with Charlotte and Mr. Wickham; pictures, shared places and Lydia's live location |
| `texts` | Texts | Apple Messages `chat.db` | Elizabeth and Jane |
| `photos` | Photos | Apple Photos library | Elizabeth's photographs, with people tagged on their faces, albums, favorites and where each was taken |
| `walks` | Walks | Garmin | her walks, a few days' summaries with her weight that morning (Darcy's proposal was a high-stress day), and the records and badges they earned |
| `tracks` | GPS Tracks | GPX | a folder of `.gpx` files: her walks as Garmin Connect exports them, the road to Hunsford and the northern tour with waypoints where she stopped, and the route to the Lakes they never took |
| `calendar` | Calendar | `.ics` | the balls, the visits and the weddings |
| `address_book` | Address Book | vCards | everyone, with their faces |
| `drive` | Google Drive | Google Drive | her plan for the summer's tour, with her aunt's and uncle's comments; Mrs. Reynolds's guide to Pemberley, shared by Mr. Darcy, with a picture and a table; and her father's accounts, a Sheet with Lydia's marriage worked out on its own tab |
| `places` | Google Maps | Google Takeout (Maps) | what she reviewed, from the Meryton assembly rooms to the inn at Lambton; the places she starred; and her list for the northern tour |
| `novel` | The Novel | Markdown | the novel, one note per volume, one heading per chapter, each dated and placed |
| `making_of` | How It Was Made | Markdown | how every picture was made: each one with its whole prompt |

## The files

| file | what it is |
|---|---|
| `cast.toml` | who is in the story: their names and what Elizabeth calls them, their addresses (with the day a married woman's new one took over), numbers and faces' prompts; the family's photograph every family face is drawn from; the chats; the places, with where each is; her Google Maps lists (`[[place_list]]`) |
| `story/*.toml` | what happened, one `[[beat]]` per message, photograph, walk or event, one file per volume |
| `chapters.toml` | when each chapter of the novel begins in the story's time, and what its label says |
| `images.toml` | each scene's prompt, and the people whose faces it is drawn from |
| `drive.toml` | the Docs and Sheets in Elizabeth's Google Drive, in a little Markdown and plain rows; `drive.py` turns them into what Google's APIs answer, which the build serves to the `google_drive` source as `datalib-step synthesize google_drive` does for the TNG account |
| `images/` | the pictures `make_images.py` has drawn, `portrait_<seed>.jpg`, `avatar_<person>.jpg` and `<scene>.jpg`, with `made.toml`; and the two placeholders a picture not yet drawn uses |
| `images/faces.toml` | where each person's face is in each photograph, as the share of its width, its height and its longer side; `drawn` is the `made.toml` time of the picture it was measured on |
| `tracks.py` | draws the way of each walk and journey through the places the story gives, and writes the `.gpx` files |
| `novel/` | the novel as Markdown, written by `novel_from_gutenberg.py` |
| `scenes.toml` | when and where each chapter of the novel happens, and the scenes within a chapter that move to another day or place |
| `story.py` | reads and checks all of the above; every other script reads the story through it |
| `pictures.py` | what each picture is drawn from: model, seed, the pictures it is given and whole prompt |
| `scenes.py` | writes the library's copy of `novel/` with `scenes.toml`'s dates and places in it |

### A beat

Each beat has a `kind` and an `at`. Write `at` with `+00:00`: England
kept local mean time then, and the tz database would give London an
offset of -00:01:15. A beat may name its own `chapter`; otherwise it
belongs to the last chapter in `chapters.toml` that begins at or before
it. The fields each kind reads:

| kind | needs | may have |
|---|---|---|
| `email` | `from`, `to`, `subject`, `body` | `cc`, `thread` (defaults to the subject without `Re:` or `Fw:`), `labels`, `id`, `image`, `image_name` |
| `whatsapp` | `chat`, `from`, and `text`, `image`, `share` or `reaction` (an emoji on the chat's last message) | `live_to`, a second place a `share` moves to, making it a live location |
| `imessage` | `chat`, `from`, `text` | |
| `photo` | `image`, `title` | `caption`, `people`, `album`, `favorite`, `place` |
| `walk` | `name`, `km`, `minutes`, `avg_hr`, `max_hr`, `place`, `way` (what it passes, each a place or a `[lat, lon]`) | `type`, `description` |
| `journey` | `name`, `folder`, `stop` | `description` |
| `route` | `name`, `folder`, `stop` | `description` |
| `day` | `steps` | `resting_hr`, `max_hr`, `stress`, `weight` (kg, weighed that morning) |
| `review` | `place`, `stars` | `text`, `answers` (what Maps asked after it) |
| `starred` | `place` | |
| `event` | `title` | `end`, `place`, `organizer`, `attendees` (who said yes), `declined` (who said no), `notes` |

A `[[beat.stop]]` is a `place`, or a `lat` and `lon` with a `name`. One
with a `note` is a waypoint. A `journey` rests where a stop has an
`arrive` and a `leave`, which ends one segment of its track and begins
the next; its last stop needs an `arrive`. A `route` has no times.

A `place` names one in `cast.toml`. `spot`, `lat` and `lon` move it to
a particular spot nearby: the stile, the grove's gate, the top of the
rise. A `[[place_list]]` in `cast.toml` names its places in order, each
with a `note`; Google exports a list with no dates and no coordinates,
so every place in one has to be reviewed or starred too, which is where
Datalib takes them from. `story.py` refuses a name the story does not define, a beat after
the library's `now`, and a chapter label longer than the 64 characters
a label may have.

## Where things are

The places map shows the photographs, the places shared on WhatsApp, the
reviews, the starred places and the list, the waypoints of her journeys,
and the novel's chapters. A `near:` search also finds each track that
passed by. Garmin's record of a walk and a calendar event carry places
too, but no render puts them on the map: a walk's start and an event's
`GEO` reach their documents only as text.

### The GPS tracks

The files are in the library, under `inputs/tracks/GPS tracks/`, since the
app draws a track from its file.

The story says what a walk or a journey passes, and `tracks.py` makes up
the bends between, the same on every build. A walk's way is as long as
its `km`; the build stops when its stops are too far apart for that, or
too close together.

**Garmin's own record of a walk has no points.** Garmin keeps those in a
FIT file, which counts seconds from the end of 1989 and cannot say 1811.
A GPX file writes its dates out, so each walk is in the library twice: in
*Walks*, with her heart rate and her badges, and in *GPS Tracks*, as the
file "Export to GPX" gives.

## The pictures

`make_images.py` draws every picture on Modal's GPUs with
Qwen-Image-2.1, in three stages:

1. **The family's photograph** (`cast.toml`'s `[portrait]`): the five
   sisters, their parents, Mr. Bingley and Mr. Darcy in the parlour at
   Longbourn, each placed in the prompt by row and from the left. Each
   of its `seeds` is one draw of it.
2. **The faces.** A person in the photograph says where they stand in it
   (`in_portrait`), and their face is that person cut out of it alone, so
   the family share one look and stay themselves. `portrait_seed` takes
   the face from another draw; `keep` says what of the photograph to keep
   when it should differ (Jane's hair). Anyone else is drawn from
   `avatar_style`, their `avatar` and what is behind them (`seen_at`),
   with no picture given: given the photograph, the model lends the
   family's faces to strangers.
3. **The scenes**, from `images.toml`, given the faces of the people in
   them, so a person looks the same everywhere. `seed` names the draw
   chosen when several were tried; without one it comes from the id.
   Each scene is drawn after `images.toml`'s `style`, or after its own
   `style`, or after the `[look]` it names: `look = "place"` is for a
   place with no one in it, whose colours follow the weather and the hour.

`images/made.toml` records what each picture was drawn from and when,
and a picture whose record still matches is kept. A face is the top middle of
what was drawn, cut square to 512 pixels; the family's photograph stays
full size, since faces are drawn from it.

```bash
modal run examples/pride_and_prejudice/make_images.py
modal run examples/pride_and_prejudice/make_images.py --only georgiana,pemberley_view
```

Qwen-Image-2.1 is under the Qwen Research License, which allows using
the model for research and evaluation only and puts no terms on what it
draws. `notes/pictures.md` records how the look and the model were
chosen, with the candidates that were not.

**A photograph drawn again needs its faces measured again.** The build
refuses a box measured on another drawing, and a `photo` beat that names
someone `images/faces.toml` has no face for.

**Until it has run, every picture is a placeholder:** every face is
`images/placeholder_face.jpg` and every scene `images/placeholder_scene.jpg`,
a parchment card saying it is not drawn yet. The `making_of` note shows
each picture with the prompt it is drawn from, and says which are still
placeholders. It is dated when the pictures were made, not in the story:
each drawn picture's heading has a `date::` line, the day `made.toml`
says it was drawn, and the note's file the latest of them.

## The novel

`novel/` is Project Gutenberg's eBook #1342, the 1894 George Allen
edition, which is public domain worldwide. `novel_from_gutenberg.py`
turns its plain text into Markdown. It leaves out Project Gutenberg's
header and license, the illustration captions and the printer's
colophon. The first edition's three volumes (chapters 1–23, 24–42 and
43–61) become three notes, one heading per chapter, and the letters
quoted in the text become blockquotes. Each volume's properties say it
was `published: 1813-01-28`, the day the first edition came out, which
is the note's creation date in the library; it was last modified when
the build wrote its file. Rerunning the script on the same
text gives the same files:

```bash
python3 examples/pride_and_prejudice/novel_from_gutenberg.py pg1342.txt examples/pride_and_prejudice/novel
```

A heading is a node of its own (`datalib:node/<uuid>`), and the link
opens the note at that heading. The chapter labels file each chapter's
heading beside the messages from that part of the story, and a bookmark
under *Bookmarks › Pemberley* goes straight to Chapter 43.

In the app, *The Novel* opens in the sidebar to its volumes, a volume to
its chapters, and a chapter to its later scenes.

### Each chapter's day and place

The library's copy of the novel is `novel/` with `scenes.toml` written
into it by `scenes.py`. Under each chapter's heading go two lines, the
date and the place, in the form Obsidian's Dataview and Map View
plugins read:

```markdown
## Chapter 18

date:: 1811-11-26T20:00+00:00
[Netherfield Park, Hertfordshire](geo:51.8205,-0.092)
```

A chapter that moves to another day or place gets a `###` heading,
with its own two lines, before the paragraph where the move happens.
The heading is numbered after its chapter, the chapter's own heading
being its first scene: Chapter 52 goes from Longbourn to `### 52.2
Mrs. Gardiner's letter` from Gracechurch Street and back to `### 52.3
In the copse`. A heading is the anchor a link names, in Obsidian
(`[[Volume III#52.2 Mrs. Gardiner's letter]]`) and in Datalib (the
heading's own node), so the number keeps every scene's anchor distinct
and in reading order. Each volume's front matter has an empty
`locations:` key, which is what Map View looks for before it reads a
note's `geo:` links.

Datalib's Markdown render reads the same two lines
([When and where a heading is
about](../../docs/user/sources/markdown.md#when-and-where-a-heading-is-about)):
each heading's node gets the date and the place, and each scene's sits under its chapter's. So a search with
no words, sorted by date, puts each chapter and scene among the messages
of its day, and the note still reads as one book from beginning to end.
`near:`, `h3:` and `bbox:` find the chapters set at a place. `novel/` itself
stays as the script wrote it from Project Gutenberg's text; the build
stops if a scene's `starts` opens no paragraph of its chapter, or more
than one.
