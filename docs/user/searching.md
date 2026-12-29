# Searching your mirror

One query language answers everywhere you can search Datalib: the
search box at the top of the app (Enter runs it in the search you are on,
or a new tab from anywhere else; ⌘Enter always opens a new tab; and its arrow
opens Advanced search, whose every setting writes the same
words into the box; picking a place in the Library puts it at the start of
the box as `under:` and keeps the rest of your search; on a document's page,
a source's Sync or the Dashboard the box holds the `under:` of what you are
looking at, so words you add search it and taking the term out searches
everything), `datalib-applet search <data_root> '<query>'`
from a shell (no app or server needed; it prints JSON), and
`GET /applet/unified_grid_and_search_index/search?q=…` on a running
`datalib-http`. This page is that language.

```sh
datalib-applet search ~/datalib 'from:me after:2026-10-20'
datalib-applet search ~/datalib 'warp core -from:riker is:document'
```

## Words, and how they are matched

A query is free text and `key:value` terms, in any order. Its terms and
some of its free text are **filters**, which every result must pass; the
rest of its free text is **words to rank by**.

| you write | it is |
|---|---|
| `key:value`, `-key:value` (below) | a filter on a row's fields |
| `"two words"` | a filter: the row's text holds those words, in that order. Also ranked by |
| `+word` | a filter: the row's text holds the word. Also ranked by |
| `-word`, `-"two words"` | a filter: neither the row's text nor the name of the thread or page it is in holds it |
| an id, a link ending in one, an address or a number (below) | a filter: the row names it |
| any other word | ranked by |

A row's text is its message, for a row inside a conversation (a thread, a
chat, an agent session), and the whole document for a document's own row.
So `warp -breach` finds a thread whose other message says "breach", at the
message that does not; a thread every message of which says "breach", or
whose name does, is not found at all.

An email's subject is its thread's name. A quoted phrase or a `+word` in
the name of a thread or a chat finds its own row, and beside a filter
that drops that row, the messages the filter keeps:
`from:troi "shore leave"` finds Troi's email in a thread called "Shore
leave", though the email does not say it. `-"shore leave"` drops the
thread and every email in it.

Words to rank by find a message by what it says together with the name
of the thread or page it is in and the names of the places above it (a
channel, a folder, a label), as long as it says one of the words itself:
`briefing starbase` finds La Forge's reply saying "starbase" in a thread
called "Mission Briefing". A place's name alone finds the place, not
everything in it.

In a search with words to rank by, a filter also takes what a page or a
chat says for the rows in it:

- **Its author and its time**, for a row with none of its own: a page's
  headings are by the page's author and of the page's time, so
  `from:picard warp` finds his page by its text. A comment keeps its own.
- **Who is in it**, for every row: `from:riker with:picard warp` finds
  what Riker said in a chat Picard is in.

Every filter is applied before anything is ranked. The words are ranked
by what a document says and by what it means, and the two lists merged:
a document near the top of both comes first, and the closest in meaning
comes before one that only holds your words:

- **By their words:** a conversation matches when one of its messages holds
  every word, and opens at that message, or when its name does (also
  beside a filter that keeps only a reply). A page (a document, a calendar, a
  device's readings) also matches when its parts hold the words between
  them, ranked below every document that says them in one place. Words
  typed together in that order rank first.
- **By their meaning:** the documents closest in meaning, even with none of
  your words in them. With a filter that keeps only some of a document's
  messages (`from:riker`, a day, `-breach`), the document is judged by
  those messages alone.
- **By their pictures:** a photo, or a message or a note carrying an
  image, whose picture is closest to your words, for a source whose
  pictures are embedded (its `embed_images` step: a Lightroom catalog's
  or an Apple Photos library's photos, the images a Markdown folder's notes show, the files a chat's
  messages carry, the images an email carries). It opens at the photo,
  the message or the email. The same cutoff
  as meaning applies.

There is no `OR`: typed between two words it is searched as the word
"or", so `sam OR samuel` asks for documents holding both names. Search
for each separately. A search without words to rank by lists what its
filters keep, newest first.

Words match as written, ignoring case, accents, punctuation and emoji:
"runs" does not find "running", and a quoted phrase is exact. Meaning finds
the other forms of a word, irregular ones ("ran", "mice") and other
languages' included, and its synonyms. A search of nothing but punctuation
or emoji (`💐`, `*`) has no word to look for, and is refused.

Every document has some similarity to any words, so meaning needs a cutoff, or
every search would find every document:

| you write | meaning |
|---|---|
| nothing | documents at a similarity of at least 0.65 count |
| `semantic:0.75` | ask for a closer match; from 0 to 1, where 0 keeps every document. Any two texts are at about 0.45 or more |
| `semantic:off` | leave meaning out. Faster from a shell, which then loads no model |

A document whose words match counts however far off its meaning is.

A result found by meaning shows the passage that matched, which may hold
none of your words. The words of yours it does hold are marked.

A search can be in another language than the document. Meaning crosses
languages: a question in German or Italian finds an English document,
and the other way round, though often at a lower similarity, so lower the
cutoff if a foreign question finds little. Words match what you typed, so
across languages they find only what the two spellings share, such as a
name.

Meaning and pictures are both measured by EmbeddingGemma 2, Google's open
embedding model, which puts text and pictures in one space, so words can
find a picture. Your words are embedded on your own machine. Google
documents the model at
[ai.google.dev/gemma/docs/embeddinggemma](https://ai.google.dev/gemma/docs/embeddinggemma),
and its [technical report](https://arxiv.org/abs/2610.37364) gives its
scores task by task, including that on English text it ranks a little
below its text-only predecessor.

### What a search covers

A source's words are searchable once `unified_grid_and_search_index` has run
after its render; until then words to rank by, and the quoted, `+` and `-`
filters, find nothing there, and the answer says why. A source that step's `not_searched` lists is never searched. Meaning covers
a source only once its own `embed` step has run, so a source with that step
turned off is found by its words alone; its pictures, once its
`embed_images` step has run. While a sync is writing the index,
meaning answers from what the search last read, so a search stays quick; what
the sync added counts once the index has been still for half a minute.

A turned-off source does not re-render, so it can drop out of search when an
upgrade changes how documents are stored; a warning on its row says so. Turn
it on and sync it to bring it back; what it has already embedded is kept.

### Ids as free text

An id, an address or a number with its country code typed as free text
(`picard@enterprise.org`, `+12025550101`, a row's uuid) is a filter: every row that names it, in any
role, newest first. A source's own id for a record counts too, where it is
a uuid, dashed or not, and so does a link that ends in one: paste a Notion
page's link to find the page, or a link a 🔗 in the document viewer
copied (`datalib:node/…`) to find that document or message. A source id
that is not a uuid, such as a Gmail id, is not read this way, and nor is
an email's `Message-ID`, though it looks like an address: search for
either with `id:` (below).

### A pull request, by what people call it

`warp-core#1701`, `enterprise/warp-core#1701`, GitLab's `warp-core!1701`
and a link to any of them find the same things: the pull request, and
whatever mentions it in any of those spellings. Typed alone, it is
searched by words and not by meaning, which would add everything that
talks of the repository (`semantic:on` asks for that too); with other words
it counts as one more word. `"warp-core#1701"` in quotes keeps only that
spelling, and `id:warp-core#1701` only the pull request itself.

### The text a search reads

What the words and the meaning search over is each item drawn plainly:
who wrote it (with their address, where it is an email or a phone
number), to whom, when, its labels, then what it says, with links as
their text. A Beeper, Discord, Google Chat, Notion, Signal, Slack, Todoist
or WhatsApp message holds only its people's ids. `from:riker` and
`mention:riker` always find who wrote it and who it mentions. The words
do too where the library looks names up for search, which a new one does:
under the name you gave the person in the contacts app, else the one the
source gives. It is **Names in search** in the form of any of those
sources, under Advanced options, and `params.resolve_names` in the config
([`config_model.md`](../dev/config_model.md#the-fan-ins-read-exactly-their-inputs)).
A page that is not a conversation (a file, a calendar's
event, a contact's card) opens with a line naming its source, then a
line for where it sits and one for each place it is filed under
(`In: Bridge › Senior Staff (Contact Group)`), so the name of a folder,
a calendar or a contact group finds the pages in it, by its words and
by its meaning. `datalib-step index-text <data root> --source <id>` prints it
for every document of a source; `--document <id>` for one, `--at
<commit>` as it was at a commit of the source's render store, and
`--chunks` as the pieces the meaning embeds. A program should ask for
`--json`, one object per document, since a document can hold lines that
look like the headers.

## Keys

| you write | finds |
|---|---|
| `key:value` | rows whose `key` is `value` |
| `-key:value` | rows whose `key` is not `value` |
| `key:"two words"` | a value with a space in it |
| `key:*` / `-key:*` | rows with any value there / with none |
| `before:2026-10-01`, `after:2026-10-01T09:00` (`since:` is `after:`) | rows last active before or after then — a thread's last message, a page's last edit, an event's start. See "Writing a time" below |
| `deleted_upstream:*` / `-deleted_upstream:*` | what you deleted from its folder and told Datalib to keep / everything else |
| `is:document` / `-is:document` | one row per document (a thread, a conversation, a page) / only the rows inside documents |

The keys for what a row is and where it lives are `source:` (a
source by its id in the config), `kind:` (`Email`,
`Slack Message`, …), `subject:`, `channel:`,
`account:` (an email account), `calendar:`, `project:` (a project, a
repository, a folder a source files its conversations in), `id:` (one
thing, by the id its source gave it, by Datalib's, or by what people call
a pull request),
`under:` (anything in the Library by Datalib's id for it, and
everything under it), `at:` (what is
directly in a place, below), `org:` (an organization: a Claude org, a
Slack workspace, a Discord server), and the id of any
other column the grid shows (`created_at:`, …) but a contact card's name, email
and phone: `with:` finds a card by any of those (below). These match the
whole value. `source:`, `kind:`, `subject:` and the keys that find a
thing by its name (`channel:`, `project:`, `org:`, `account:`,
`calendar:`) match it in any case: `kind:email` is `kind:Email`. `id:`,
`under:` and a column's id match it as stored, case and all. A uuid
matches however it is written: 32 hex digits, with or without the four
dashes, match the same uuid however its source stored it, dashed or not,
in capitals or not.

A problem, something Datalib could not fully fetch or show, is a node
under what it is about, and four keys are its alone: `severity:`
(`error`, when the thing is not in your library, or `warning`, when part
of it is not or it was changed), `code:` (what went wrong in one word,
`render_failed`), `step:` (the step that found it,
`slack/ingest` for the download, `slack/render_markdown` for making it
readable) and `muted:` (`no`, or `yes` for one you muted: muting files it
under *Muted problems* in the Annotations app). The red and yellow
numbers on a source or a step are searches like these: each is how many
`kind:Problem source:slack muted:no` finds, and double-clicking it opens
them. `kind:Problem under:<uuid>` lists what went wrong with a thing and
with everything under it, and `-kind:Problem` leaves problems out of a
search. What a download could not fetch is under the message, page or
file it belongs to, or under the nearest thing that would hold it; what
went wrong with the download as a whole, such as a channel your config
names that is not there, is under its step. So is what any other step
could not do: a picture that could not be embedded is under its message,
and a program that tried to reach the network under the step that ran
it. A download's problems show once the source's `render_markdown` has
run after it; those of a source that is only downloaded (Linear,
`media`, `file_inventory`) once the index has.

`under:` and `at:` also take a uuid at the end of a slug or a link,
such as the one a chip copies. A link to a Notion page carries Notion's
id for the page, not Datalib's, so it goes after `id:` instead.

`channel:` and `subject:` find things by name and keep everything under
them, however deep. `channel:bridge` keeps every Slack or Discord
channel named `bridge` (written without its `#`), its threads, their
messages and their reactions; `channel:"Senior Staff"` keeps a named
Google Chat space of that name and its messages. A Google Chat group
chat or direct message is no channel, and nor is a calendar or an
address book of that name (`calendar:` finds a calendar). `subject:` keeps a
document of that name and every row in it: a thread, a conversation, a
page and its comments. A pull request's name ends in its repository and
number (`Fix the replicator (warp-core#1701)`), and its title alone finds it
too. A Slack
thread, and a Notion comment thread, is named for its first line.
`channel:*` keeps everything under any channel, and `-channel:*`
everything under none.

`project:`, `org:`, `account:` and `calendar:` work the same way, each
on its own kind of thing. `project:` finds a Claude, ChatGPT, Claude
Code or Codex project, a GitHub repository or GitLab project, a Todoist project, a
Google Takeout product (`project:"Google Chat"`) or a Facebook inbox or
group (`project:Messenger`). `org:` finds a Claude organization, a Slack
workspace or a Discord server, `account:` an email account and
`calendar:` a calendar, each by the name the source shows:
`calendar:Bridge klingon` finds the Bridge calendar's events that
mention Klingons.

`id:` takes the id as the source spells it: an email's id in Gmail or
on a JMAP server, a Notion page's id, a Claude or ChatGPT
conversation's. An email is also found by the `Message-ID` its sender
stamped on it, without the angle brackets:
`id:briefing-001@enterprise.starfleet`. A Notion page's id can be copied from
the end of its link, where Notion leaves out the dashes:
`id:1701d000abcd4e00a0000000000000ef` finds the page whose id Notion's
API writes `1701d000-abcd-4e00-a000-0000000000ef`. Any id that is not a
uuid matches only as written, case and all, since some sources' ids
differ only in case (two comments on one Google Doc can). Where one id
is not enough to name a record, the value joins several with `#`: a
Slack message is `<channel>#<ts>`, a ChatGPT message
`<conversation>#<message>`. Two sources can use the same id, so add
`source:` when that matters.

`id:` is the exact match, unlike an id pasted as free text (above):
the rows whose source id is that value, and nothing else.

`under:` takes the id Datalib gave anything in the Library (a source's data,
a channel, a thread, a conversation, a page, a folder, an album) and keeps
it and everything under it, however deep; Keep only on a Name cell writes
it. `under:` a source's data keeps what `source:` does. What is filed in a
place is under it, and under every place above it: `under:` a folder of
albums keeps the photos in each album, and `under:` a keyword the photos of
the keywords inside it, as Lightroom shows a collection set or a parent
keyword. A message and a reaction are in the Library too: a message's own id
keeps that message and the reactions to it, and a Google Doc comment's id
keeps the comment and its replies.

`at:` takes a **place** (a channel, a label, a folder, a page or a
heading in one) by its id, or the link its chip copies, and keeps what is
directly in it: a channel's threads and their messages, the threads
filed under a label, a page and the headings and pages in it. It also takes a thread
or a chat, for what is in that. What is in a place below it is not
directly in it, so a Slack workspace, which holds only channels, finds
no thread: `under:` finds those. A place picked in the Library is
searched `under:` it, and its chip's menu in the search box switches to
`at:` and back; `GET /library/children` ([the route](applets.md#places))
lists the ids.

### Several filters at once

Every filter in a search holds at once, whatever order you write them
in, and the same key twice is two filters:

| you write | it keeps |
|---|---|
| `under:A under:B` | what is under both: B's rows when B is inside A, a photo filed in two albums, or nothing when the two share nothing |
| `under:A -under:B` | A with B cut out of it |
| `after:2026-01 after:2026-03` | from March: the later start holds, and the earlier end |
| `-after:2026-03` / `-before:2026-03` | what was last active before March / since March began, and what has no time |
| `kind:Email kind:Photo` | nothing, since no row is both |
| `-kind:Email -kind:Photo` | everything else |

So there is no "or". `is:document` and `-is:document` are the exception:
the last one written is the one that counts.

### Writing a time

`before:`, `after:` and `since:` take any of these. A time with no zone
is your machine's.

| you write | it means |
|---|---|
| `2026-10-01`, `2026/10/01` | midnight starting that day; the second is how Gmail writes a day |
| `2026-10`, `2026` | midnight starting that month or year: `before:2026` is everything before 2026, `after:2026` everything from its first day |
| `2026-10-01T09:00`, `2026-10-01T09:00:00-07:00` | that moment |
| `-30d`, `-12h`, `-2w` | that long before now: days, hours or weeks, with the sign, as a source's `since` is written |
| `"Tuesday, April 3, 2029"`, `"3 Apr 2029 at 9pm"`, `"Tue Apr 3rd, 2029 at 08:30"` | a day, or a day and a time, in words: in quotes, with the year. A weekday the date does not fall on is refused |

Anything else is refused, with a line saying why, rather than ignored.
`since:-30d` is the last thirty days.

### Dates and words together

`after:` and `before:` keep each message by its own time, and a
document (a thread, a chat, an agent session) by its last message. A
chat that runs over several days is kept for any day it was active,
and without free text you see only that day's messages. With free text,
both its words and its meaning rank the chat by its messages in the
window alone, and it opens at one of them.

`GET …/search/keys` lists every key a root has, and
`…/search/values?key=…&typed=…` the values one takes, most rows first.
A key the search does not have is refused by name rather than ignored,
so a typo never quietly matches everything. A value no row in the
library matches is refused too, naming the values the key has (the
ones `…/search/values` lists first), so a typo never quietly matches
nothing: `kind:Emial`, `channel:` a name no channel has, `camera:` in a
library whose photos name no camera. A value Datalib or your config
defines finds nothing instead while no row has it: `kind:Problem` with
no problems, `source:` a source that has not synced yet, `step:` a
configured step, `code:` any problem reason. A person (`from:`, `to:`,
`with:`, …) and what you said in the Annotations app (`label:`,
`rating:`, `pick:`, `comment:`) are never refused: a name nobody has
there finds nothing. Nor is an id (`under:`, `id:`): one your library
does not have finds nothing. A value can still find nothing beside the rest of
a search; that is an answer, not a refusal.

## People

A person is found by the part they played:

| key | finds rows where the person |
|---|---|
| `from:` (also `author:`) | wrote it |
| `to:`, `cc:`, `bcc:` | was in that header |
| `recipient:` | was in any of them |
| `mention:` | was mentioned, where the source marks mentions up |
| `with:` (also `involves:`) | played any of those parts, or took part in the conversation the row is or is named after (a direct message's other party, even where only you wrote), or was invited to the event, or is who an address-book card is about, or is tagged in a photo |
| `pictured:` | is tagged in a photo, on a face or by a person keyword. Photos and Lightroom each have an id of their own for whoever they tag, so `pictured:contact:<id>` finds a contact's photos once their tag is on the contact: right-click their chip on a photo and choose *Add to contacts…*, as you would an address |

The value can be:

- **An address or number** (`riker@enterprise.org`, `+12025550101`), or
  any handle as Datalib writes it (`email:…`, `tel:…`,
  `slack:T…/U…`, `github:jlpicard`): that person exactly. A number is
  one number however it is written: `from:+12025550101`,
  `from:"+1 (202) 555-0101"` and `from:"(202) 555-0101"` find the same
  rows, whichever way each source wrote it. Without its country code it
  finds every number that ends in those digits. Either way it finds a
  text, a call or (with `with:`) an address-book card that has the number
  with no country code.
- **A quoted name** (`from:"Will Riker"`): any name holding those
  words in that order, each whole (`from:"Riker"` finds "Will Riker
  <riker@…>", `from:"Rik"` does not), and every handle a source showed
  under exactly that name. `label:"Away"` likewise finds the label
  "Away Missions".
- **A bare word** (`from:riker`): any name or handle holding it, so it
  finds Riker under every spelling a source used, and anyone else whose
  name holds it.
- **`contact:<id>`**: every handle linked to that contact in the
  contacts app. The app writes this for
  you when you pick a person from the search box's suggestions.
- **`me`**: you. See below.

## Where it was

| key | finds rows |
|---|---|
| `h3:` | an [H3](https://h3geo.org) cell at any resolution, 15 hex digits (`h3:86283082fffffff`): every row whose location H3 files under that cell. H3's coarse cells do not exactly hold their finer ones, so a row just inside the hexagon's edge on the map can be filed under its neighbour, and one just outside under it. The places map counts a hexagon the same way, and double-clicking one writes this key, so what it finds is what the map counted |
| `near:` | a circle: a point as latitude, longitude and a radius in `m` or `km` (`near:51.5,-0.12,2km`), or an H3 cell and a radius around its centre (`near:86283082fffffff,500m`). Every row within the radius, and some up to about a tenth of the radius further out, since the circle is covered by H3 cells. A place chip's "Everything within 1 km" and the photo card's "photos within 5 km" write one |
| `bbox:` | a box of longitude and latitude, `bbox:west,south,east,north` in degrees as GeoJSON orders it (`bbox:-122.52,37.70,-122.35,37.83`): every row located in it, and some outside it by up to about a quarter of its width, since the box is covered by H3 cells. A west greater than its east crosses the antimeridian. The places map's "Search this area" writes one |

What has a location is a photo whose camera recorded one, a message that
shares one, a note's section that names one, and a waypoint of a GPX file. A place's name (a
photo's city, a landmark) is no key: type it as a word, and it finds the
photo's document, which names it. Everything else has
none, so it is in no box, and `-bbox:` keeps it:
`-bbox:-12,35,40,72` is everything but what was in Europe, most of it
with no location at all. Add `source:` or `kind:` to ask about photos
alone.

Two boxes keep what is in both, so a second one narrows the first, and
`bbox:-170,5,50,75 -bbox:-12,35,40,72` is a box with a piece cut out of
it. A box's edge is not exact, in or out.

**A recorded track is found by everywhere it went.** `h3:`, `near:` and
`bbox:` find a [GPX track](sources/gpx.md) that passed through, and with
`after:` or `before:` beside them, one that was there at that time:
`near:44.43,-110.59,2km after:2024-06-01 before:2024-07-01` leaves out a
track that passed in May, even if it ran on into June somewhere else. A
time alone finds every track that was being recorded during it. Tracks are kept
by H3 cell, about 350 m across unless the source is set otherwise, so one that
passed a cell's width outside the place can be found too. The places map
shades the cells they went through, under what has a place of its own.

## Labels, photos and what is in them

| key | finds |
|---|---|
| `label:` (also `in:`, as Gmail writes `in:sent`) | an email's labels and mailboxes; a photo's keywords (and the keywords above them), the people tagged in it and its albums; and what you filed under a label of your own, or a label inside it, in the Annotations app (below) |
| `caption:` | a phrase in the text, as if quoted: `caption:"shore leave"` finds what `"shore leave"` finds. A photo's caption is in its document, so free text finds it; the key is kept for searches saved with it |
| `keyword:` (also `tag:`) | a photo's keywords, and the keywords above them in the keyword tree |
| `rating:` | a photo's stars, and the stars you gave anything, `1` to `5`: `rating:4` exactly, or compared, `rating:>=3`, `rating:<2` (`>`, `>=`, `<`, `<=`). `-rating:*` is the unrated ones |
| `pick:` | `pick:up` or `pick:down`: a Lightroom photo picked or rejected, and what you gave a thumbs up or down |
| `comment:` | what you wrote a comment on whose words hold the value: `comment:"warp nine"` |
| `time_zone:` | `time_zone:unknown`: a photo whose camera recorded no time zone, in a source that names none (Lightroom's `capture_time_zone`), so its time was read as UTC. The one value it takes |
| `collection:` (also `album:`) | the collections a photo is in: in Lightroom its collections, the Quick Collection, a saved book, slideshow, print or web gallery, and a publish service's collections (Flickr, Hard Drive, …). A collection inside a set answers to its own name, each set's name above it, and its whole path, `"Trips › Japan"`. A smart collection is a saved search, not a list of photos, and is not one |
| `camera:` | the camera model a photo was taken with, as the camera named it: `camera:"Canon EOS R5"` |
| `lens:` | the lens a photo was taken with, as the camera named it: `lens:"50.0 mm f/1.8"` |

## What you said

The labels you make in the Annotations app, the stars and thumbs you
give, and your comments are found by `label:`, `rating:`, `pick:` and
`comment:` beside what the sources said, as you make them: nothing is
indexed again. A label inside another is a kind of it, so `label:Work`
finds what you filed under "Clients" inside "Work". What you said is
about a thing, and finds the rows of that thing: a document's rows, a
message, a photo, what is in a place, and, for a contact or an address,
every row they took part in under any of their handles. An agent's
suggestion finds nothing until you say Yes to it. The app draws what you
said with ✊, so it is told from a source's own
([the Annotations app](annotations_app.md)).

**To say something about many results at once**, select them, in List or
in Table:

- ⌘-click (Ctrl-click) adds or takes one away, Shift-click extends the
  selection, and ⌘A takes every result loaded. Both views show the same
  selection.
- Right-click any of them, or press *Annotate*, for stars, thumbs and
  labels, *New label…* included. A tick is for what all of them have, and
  "mixed" for what only some do.
- Or press 1 to 5 for stars, and 0 to clear them.
- Or drag them onto a label under Annotations in the sidebar: onto
  *Bookmarks* or a label inside it to bookmark them.
- ⌘Z (Ctrl+Z), or *Undo* on the message at the bottom, takes back the
  last of these.

## `me`

`from:me`, `to:me`, `with:me` and the rest find you, in every source
that can say which person is you. `me` matches:

- the "Me" a source shows you as, where it shows you that way (a
  phone's message backup, an AI chat), and, in a phone's backup, the
  recipient of every message someone else sent you;
- every handle a source says belongs to the account it mirrors;
- every handle on a contact you marked as you: choose *This is me* from
  the ⋯ menu on its page. Add an old address, a second number or your
  Notion user to that contact and `me` finds them too, from the next
  search on.

A handle counts in every source once one source has said it is yours.
If your mailbox is `picard@enterprise.org`, a calendar event organized
by that address, or a Google Chat message from it, is yours too.

A quoted `"me"` is the word, not you.

Your number or address is narrower than `me`: `from:+12025550100`
finds only what a source records as sent from that number, not
everything you wrote. A phone's backup records the number an MMS was
sent from, but not a plain text's, so `from:me` finds your texts and
your number finds only your MMS.

| source | what `me` knows you by | what it cannot find |
|---|---|---|
| Email | the mailbox's address | |
| Slack | the signed-in user, and the address on their profile | `to:me`: Slack has no recipients; use `mention:me` or `with:me` |
| Discord | the signed-in user | `to:me`: Discord has no recipients; use `mention:me` or `with:me` |
| Beeper | the account's own person, by the handles Beeper lists | |
| GitHub, GitLab | the signed-in user | |
| Google Chat | the signed-in account, by the address latchkey names it by | `to:me`: Google Chat has no recipients; use `mention:me` or `with:me` |
| Google Drive | the account's address | |
| Google Takeout (Chat) | the account's address | |
| LinkedIn | the owner's main address, on their posts and comments | their messages, which LinkedIn files under their profile link |
| Facebook | the owner's name and their profile's first address | |
| Claude, ChatGPT | "Me", and the account's address | |
| WhatsApp, Signal, Messages, SMS backup, Google Voice | "Me", as the author of what you sent and the recipient of what you received (texts, and Google Voice's voicemails; not call logs) | your number, where another source names you by it: these backups do not say it, except as below |
| SMS backup, besides | every number you sent an MMS from, each phone or SIM you used | a number you only ever sent plain texts from, which the backup does not record; one Android wrote as `insert-address-token` |
| Claude Code, Codex | "Me" | |
| Notion | the owner of the personal access token, by their address, else their Notion user | everything, when the token is an integration's: it belongs to the workspace, not to you |
| Calendar | the account's address: Google's, Calendly's, or a CalDAV login that is one | everything, for a folder of `.ics` files or a CalDAV login that is a username |
| The rest | an address another source already marks as yours, or a handle linked to a contact you marked as you | anything under another name |

Two more limits, whatever the source:

- **`to:me` needs you as a recipient.** Email lists you in its headers,
  and a phone's backup received every message in it that you did not
  send. Slack, Discord, Beeper, Google Chat, Messenger and LinkedIn messages
  name no recipient: a message there reached everyone in the
  conversation, so use `mention:me`, or `with:me` for the conversations
  you were in.
- **"Me" takes part in no conversation.** You are in every conversation
  in your own backup, so it would tell none apart: `is:document with:me`
  lists the email and Slack threads you were in, but not a chat where
  you appear only as "Me". Your messages in it are still found.

An address you no longer use, or a handle no source can tell is yours
(a second phone, an old login), is `me` once it is linked to a contact
you marked as you.

## Sorting and grouping

A search with words comes best match first, and one without newest first,
with the newest at the top in the List and the Table alike. Where some of it
is still to come, a calendar's meetings ahead, the Table opens at now: scroll
up for those, and **Now** brings you back. What arrives while a sync runs
shows at the top if you are there, until it would push the row you picked out
of sight; if you have scrolled on, the Table stays where you are reading.

The app's **Sort** control and the table's column headers ask for another
order; so do `--sort` and `sort=`:

```sh
datalib-applet search ~/datalib 'with:riker' --sort touched_at:desc
datalib-applet search ~/datalib 'label:"Away"' --sort size_bytes:desc,author_ref
```

A sort names a column of the grid and a direction, `:asc` (the default) or
`:desc`, each column breaking the ties of the one before: `touched_at`,
`created_at` and `modified_at` for dates, `size_bytes` for size, `author_ref`
for author, `name_ref` for name, and any other column the table shows.
Text ignores case, and a row with nothing there comes last in either
direction, so `touched_at:asc` opens on the oldest row that has a date. A
sort this search does not have comes back in `errors`, and the rows in the
default order. A row has several labels and people, so neither is a sort.

Sorting a search with words reorders everything it found, down to the cutoff
above. Raise the cutoff if a date-sorted search shows too much.

The table's **group by** does the same with `--within` and `/search/groups`:
every group with its count, then each group's rows a page at a time.

## When the search says no

A part of the search that cannot answer costs that part, not the rest: until
the embedding model is on this machine (the first sync of a source searched by
meaning downloads it), you still get what your words match, with a line above the results saying what is missing,
`query_echo.partial`.

The answer's `refused` says why a query was not run: a key the search
does not have, `is:` with a word it does not know, a value no row in the
library matches, a `contact:` on a
root without the contacts app, `me` on a root whose index has not
synced since it learned which handles are yours, or `tab=` / `--tab`
(a search has one answer, every way of matching merged).

Either way `datalib-applet search` prints what it has and the reason, and
exits 1, so a script cannot take a refusal or a partial answer for an
empty or a whole one.
