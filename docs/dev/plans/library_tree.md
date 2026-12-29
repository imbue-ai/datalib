# The Library tree holds everything: Manage, folders, links, pins

*Proposal (2026-11-28), revised 2026-11-29. Of it, §"What a node is"
is built (#2119), and so are order-of-work steps 1 (§1, status on
every chip), 2 (every group chip's menu is its Sources row's), 3 (one
route answers every level of the tree), 4 (§2's areas, a source's
steps and the Manage area) and 5 (§3's folders and links under
*Home*, kept simpler than §3 first said; what was left is under step
5), and 6 (§4, pinning any node, with the Sources pin moved to
*Manage*), and 8 (§2 revised 2026-11-30: a source's data under
*Sources*, its group and steps under *Manage › Sources*). Step 7's
first part is built; how a search reads everything under a node is
decided (2026-12-03): a walk of the tree, built in #2241.
What the screens did was seen by using the TNG demo
(`//datalib:dev_tng`) on 2026-11-28; what
the code does was read from the tree on 2026-11-29, after #2112, #2113,
#2120 and #2124 landed. Thad's answers are written into the sections
they settle; §"Questions" lists what is still open.*

*Since revised (2026-12-18), and not written into the sections below:
the top of the tree is Data, Contacts, Annotations, Bookmarks and
Manage. There is no Applets level at the top (§2 put Contacts,
Annotations and Time series under one); Time series is a view of Data
and of the nodes that have one; and Home is shown as Bookmarks. What
the tree does today is in
[`applets.md`](../../user/applets.md#the-library-tree).*

## The idea

Unix lets one program list, open and link anything because everything
is a file with a path. Datalib can do the same with a **node**:

1. Everything a person deals with has a `datalib:` name, and so a link:
   a source, a step, a place (a channel, a label, a folder upstream), a
   document, a contact, a contact label, and the new things below.
2. Everything sits somewhere in one tree, the Library, and is browsed
   and opened from there.
3. A node need not be a document. A document is a node that has
   markdown; a folder, a label, an account or a database is a node with
   none, and each is a node of its own rather than something the
   documents inside it describe (§"What a node is").

This plan does four things with that:

1. Every source and step chip, wherever it is drawn, shows its sync
   status and its problem counts.
2. The Sources card's content moves into the tree, as a *Manage* area.
3. A person can make folders in the tree and put links in them, to
   any node.
4. A person can pin any node of the tree to the sidebar.

## What a node is

Built (#2119). Everything in the tree is a data node, as everything on
Unix is a file, and a document is one kind of data node: one with
markdown. Every row of a render store is filed under an **owner**:

- **a document** owns its rows and its own node: a thread, a page, a PDF,
  a photo;
- **a data node a render emits on its own** owns itself: a folder, a
  label, an account, a Notion database. Its render unit lists it from
  where the source keeps such things and removes it by not emitting it
  again, as a thread deleted upstream goes.

Before, a container that was no document lived only as a copy in every
document under it, and went with the last copy: a label on 10,000
threads was stored 10,000 times, and an empty label or folder could not
be in the tree at all. Which containers a source shows follows what a
person sees upstream (`grid_rows.md` §"`parent_uuid`, …"):

- **Every one the source lists**, empty or not, where the source is the
  app's own organisation of what is mirrored: an email account's
  mailboxes, a Lightroom catalog's folders, keywords and collections,
  an account's calendars, the address books a contacts source lists.
- **Only those its documents are in**, at any depth, where the source
  mirrors one kind of thing out of something larger: a PDF source's
  folders, a Drive's folders, the Notion pages and databases above a
  mirrored page, the Slack and Discord channels a stored message is in,
  a forge's repositories, an agent's project directories, the ChatGPT
  projects and custom GPTs a stored conversation was held in.

So the Library tree is the whole table of contents of a source, and
Notion's generated "Table of Contents" document is gone, and every
source emits its containers: no document carries a copy of one.

## What is there now

Seen in the demo:

- **The Library is not in the sidebar.** It is opened from "+ New
  card"; the sidebar's pinned tabs are Dashboard, Search, Sources and
  Contacts. On first open the tree pane stayed blank for about three
  seconds before the tree drew.
- **The tree's top level is *Contacts*, then 24 sources in config
  order.** The groups that are not sources are left out: the two `diff`
  groups, Grid and Search Index, Time Series Index. Under a source are
  its places (a Slack workspace, then its channels).
- **A tree node shows no status and no problem count.** The Sources
  card shows both: `google-takeout` carries a red 1 and an amber 6 beside
  its name, and so does its Import step.
- **The tree's right-click menu is shorter than the Sources row's.**
  Both have Open, Browse this data, Sync now, Turn off, Show commit
  history, Show step log, Copy path, Reset…. Only the Sources row has
  Edit settings…, Rename…, Compare two versions…, Show sync dashboard
  and Remove from config.
- **The Sources card is already a two-level tree**: a group's chevron
  shows its steps (Import, Render markdown, Semantic indexing), each
  with its own status, size and problem counts. Its other columns are
  Actions (browse, sync, chart, on/off), Status, Items, Modal spend and
  Size. Above it: Sync everything, Packages, Add source.
- **The Sources grip reorders `config.toml`**, and refuses an order
  against the data flow (`config_model.md` § "What the Manage screen
  and the wizard make of it"). So the Sources order is the pipeline's,
  not one a person can arrange freely.
- **Edit settings is a modal** over the Sources card.
- **A source's own card** (double-click its chip) has the chip with its
  counts and a status mark in its header, then Documents and Sync tabs.
- **A group's status can hide a step that never ran.** After "Sync now"
  on `slack`, every source row read "Succeeded seconds ago", because the
  index ran and then each source's `embed`. `google-takeout` read
  Succeeded while its Import read "Never run" and held the error. That
  is the documented rule (a step that never ran is passed over while a
  sibling has run), but a green check on a chip would say more than the
  row does.
- **The sidebar is already a tree of cards.** An open tab's menu has
  Move up, Move down, Put in a new container, Rename…, Pin and Close.

I did not see a running state: the TNG sync finished in under a second.

Read in the code:

- **No backend route builds the tree.** `LibraryCard.ce.vue` puts each
  level together from `GET /api/manage/rows`, the grid applet's
  `/sources_with_places` and `/places/{parent}`, and the contacts
  applet's `/labels` (`cards/library.ts`).
- **Nothing a person arranges in the tree is saved**, but which nodes
  are expanded, kept in the card's state in
  `system/ui-state/layout.json`.
- **A source or step chip already receives its whole Manage row**
  (`EntityView` from `POST /api/entities`), status and problems
  included, and draws only a dot for the loud statuses (running,
  waiting, queued, failed, blocked, interrupted; `cards/entities.ts`).
  Drawing more of what it receives costs no request.
- **Chips colour a status their own way.** `statusTone` and
  `cards/tones.css` decide a state's colour on the Sources card, the
  Dashboard, the grid and the pass menu (#2113), but `chip.css` keeps
  its own dot rules: waiting and queued are blue on a chip and yellow
  everywhere else, blocked and interrupted red on a chip and amber
  everywhere else.
- **The Status column already has a mark per state**:
  `config/glyphs.ts::STATUS_GLYPHS`, and a spinner for running
  (`cellRenderers.ts::renderStatus`).
- **A busy group's status label already counts its steps**: "Running:
  Download · 1/3 complete" (`manage/group.rs::sync_progress`,
  `busy_label`).
- **`POST /api/entities` rebuilds every Manage row for each batch.**
  Chips ask again at most every 5 s during a sync, and Manage rows and
  chips asked at one moment share one read of the problems (#2120). So
  a page costs one rebuild per 5 s however many chips it draws;
  `sources_from_memory.md` (deleted; in git history) is the plan that
  makes the rebuild itself cheap. Until then a chip's status can trail
  the Sources row by up to 5 s.
- **A data node already has a name**: `datalib:node/<uuid>` names a
  channel, a label, a folder or a page by its uuid in `nodes`, and
  opens its node card at `/name/node/<uuid>`
  (`datalib/backend/uri/README.md`).
- **A `[[groups]]` entry takes `id`, `name`, `type` and `description`
  only**, and the loader refuses any other field.
- **A place's uuid is minted from upstream ids** by the render
  ([`entity_ids.md`](../entity_ids.md)), so a link to a channel should
  survive a re-render. A test has to show it (step 4).

## 1. Status on every source and step chip

A chip gets one mark after its name and, when there are any, its
problem counts. **The mark is the Status column's**, at chip size: the
glyph `STATUS_GLYPHS` gives the state, or the spinner for running. Its
colour is the tone `statusTone` gives it, from `tones.css`, so a chip
and every other screen agree:

| state | mark | tone |
|---|---|---|
| running | spinner | blue (`run`) |
| waiting, queued | pause, hourglass | yellow (`wait`) |
| failed, not loaded | filled or outlined alert | red (`error`) |
| stopped, interrupted, blocked, can't run | stop, warning, block | amber (`warn`) |
| succeeded, up to date | check, double check | green (`ok`) |
| never run, off | empty circle, switch | grey (`muted`) |

Then the red and amber problem counts as the Sources card draws them
now, less the muted ones. The hover keeps what it says today, which for
a busy group already includes "1/3 complete", and adds when the status
began.

What it takes:

- The chip draws from the `EntityView` it already has; `entityLook`,
  `drawChip` and `chip.css` change, and `chip.css` loses its own dot
  rules. `quiet` stays for places that draw the status and the counts
  beside the chip (the Sources card's Name and Status columns), and
  drops both.
- **The group's mark is decided by its worst step, not its last.** A
  group whose Import never ran or failed does not get a green check
  because its `embed` succeeded. The Sources card's Status column takes
  the same rule (decided 2026-11-28), so the chip and the row agree;
  `config_model.md` § "What the Manage screen and the wizard make of it"
  changes with it. Worst means, in order: running, waiting, failed,
  not loaded, interrupted, queued, stopped, blocked, can't run, never
  run, then the last step's. Blocked comes after stopped because a step
  blocked by a stopped or failed one before it says less than that
  step. One case keeps the rule that
  `b54f515f3` added: a step that has never run counts as never run
  **only when a step after it, in pipeline order, has run**; otherwise
  the sync has not reached it yet and it is passed over. So a demo
  baked without its `embed` steps still reads Succeeded, while a source
  whose Import never ran but whose render did reads Never run.
- **Every source and step chip shows it**, a chip in a document's text
  included (decided 2026-11-28, to be tried and looked at). Other chips
  (people, dates, places) are unchanged.
- It adds no request: the status is in the answer each chip already
  asks for. A chip's mark can trail the Sources row by up to 5 s during
  a sync until `sources_from_memory.md` (deleted; in git history) makes
  the answer cheap enough to drop #2120's throttle.

The Library tree's source nodes are already chips, so they get the
status with no change of their own.

## 2. A *Manage* area in the tree

The top level is Datalib's, as `/` is the system's on Linux: three
areas Datalib fills, and one the person fills (§3):

```
Library                      (Datalib's; fixed)
├── Data                     (each source's data; was *Sources*)
│   ├── google-takeout ✓ 1 6 (its group's status and counts, then its places)
│   │   └── Gemini Activity
│   ├── slack
│   └── …
├── Applets                  (decided 2026-11-28)
│   ├── Contacts             (as the tree's Contacts is now)
│   │   └── senior-staff     (a label)
│   └── Time series
├── Home                     (the person's, as /home/<user> is)
│   └── Work                 (a folder the person made)
│       ├── → google-takeout (a link to the source)
│       └── → #bridge        (a link to a Slack channel)
└── Manage                   (the config and the state)
    ├── Sources              its pane is the Sources table
    │   ├── google-takeout ✓ 1 6
    │   │   ├── Import  1 6
    │   │   ├── Render markdown
    │   │   └── Semantic indexing
    │   └── …
    ├── Comparisons          tng_contacts-diff, slack-diff, with their steps
    ├── Indexes              Grid and Search Index, Time Series Index
    ├── Applets
    ├── Packages
    └── config.toml
```

**Each applet a person opens is a node under *Applets***, with its
own children, as *Contacts* has its labels. A package's applets land
there too, so the top level does not grow with each package. *Manage ›
Applets* keeps what is about running them: their state, their
settings, their log. An applet that only serves other screens (the
grid and search index) is not listed under *Applets*.

**A source is three things, kept in two places** (decided 2026-11-30,
replacing 2026-11-28's "a source's steps are its first children"):

1. **its data**: the places and documents its steps brought in;
2. **its config**: its `[[groups]]` entry and its steps' `[[steps]]`
   entries;
3. **its state**: each step's status, last run, log and problems.

The data is under *Data*, the top-level area called *Sources* until
then. The config and the state are under
*Manage › Sources*: the source's group, with its steps under it, as
each comparison and index is under *Manage*. Before, a source's steps
were its first children under *Sources*, ahead of its places: three
or four rows of machinery before Slack's one workspace, and Garmin's
four steps with no data beside them.

- **The group keeps its name**, `datalib:group/<id>`, which names the
  config entry, and so lives under *Manage › Sources*; each step,
  `datalib:step/<id>`, lives under it.
- **A source's data is a node of its own**, `datalib:node/<uuid>`, its
  uuid minted from the source's id by the one rule
  ([`entity_ids.md`](../entity_ids.md)), as an area's is from its key
  (`datalib_uri::library::source_data_uuid`). It opens on the source's
  top places. Its row in the tree names its source (`source` in the
  route's answer), so the UI knows which group's chip to draw.
- **The data shows a summary of the state** (decided 2026-11-30): its
  chip is its group's chip, with the worst-step status, the problem
  counts and the Sources row's menu. That menu's *Show in canonical
  location* goes to the group under *Manage › Sources*, where the
  step that has the problem is.
- **A link or a pin made before names the group**, so it now opens on
  the group's steps under *Manage*, not on its places. Nothing
  rewrites it: the group's name always named the config entry, and the
  person can link the data node instead.

- **Picking *Manage › Sources* shows the Sources table in the pane**,
  and opening it lists the groups, in config order.
  The columns a tree row cannot hold (Items, Modal spend, Size, the
  Actions) and Sync everything, Add source, Packages stay there. A tree
  of one name column cannot replace a table for comparing sizes, so it
  does not try.
- **Picking a source's data shows its source card on the Documents
  tab; picking its group, the same card on the Sync tab**, and picking
  a step its part of the Sync tab.
- **Every chip of a group has the same menu**, the Sources row's, in
  the tree too. Edit settings opens the form as it does now.
- **Manage keeps config order**, and its grip keeps reordering the
  config. The person's own order is §3's folders, not this.
- **The Sources pin becomes a pin of *Manage*** (§4). The Sources card
  stays until the tree does everything it does; it then becomes the
  pane of *Manage › Sources* and nothing else. That table is kept for
  now (decided 2026-11-28); the aim is to delete it once the tree shows
  what people read it for, so each column it has is a question for
  later: does the tree draw it, or does nobody need it?

**Each of a source's two nodes lives in one place**: its data under
*Data*, its group under *Manage › Sources*, each in config order;
anywhere else either appears, it is a link. The groups that are not
sources (the comparisons, the indexes) are under *Manage* as before,
each with its steps and whatever places it holds.

## 3. Folders and links

**Every folder is one of two kinds, never both** (decided 2026-11-28):

1. **Made by Datalib.** *Sources*, a source, a place, *Applets*, an
   applet, a contact label, *Manage*. What is in it comes from the library: the
   config, the index, the contacts store. A person cannot drop anything
   into it or take anything out; it changes when the data does.
2. **Made by a person.** It holds only that person's links and their
   other folders. Nothing in it appears or goes on its own.

So a source is never moved: it stays in *Sources*, and putting it in
*Work* puts a link to it there. The same goes for a channel, a
document, a contact or a step.

A person's folder, like a source, has an id that is not its name
(decided 2026-11-28):

- its **id** is a uuid minted when it is made, never changed, and is
  what its `datalib:node/<uuid>` name, a pin and every link to it
  name (§"One name for a node");
- its **name** is what the person typed: free text, editable at any
  time, and two folders may share one. Renaming a folder breaks no link
  and no pin.

**The top level is Datalib's, and *Home* is the person's.** The top
level always holds *Sources*, *Applets*, *Home* and *Manage*, in
that order, as a Linux system owns `/` and a user owns their home
directory. Everything a person makes is under *Home*, so nothing
they do can hide or remove a Datalib area, and nothing Datalib adds
lands among their folders. A person's folder one level down is one
click further away; pinning it (§4) puts it in the sidebar.

A person's folder lives in one place: dragging it into another moves
it. Removing a folder removes the links in it and the folders under
it, never what they point at (one Undo brings them back, below).

**A link** names any node by its `datalib:` name: a source, a step, a
place, a document, a contact, a contact label, a Datalib area, or a
person's folder. It draws as the target's chip with a small arrow.
Expanding it shows the target's children; double-click opens the
target. Deleting a link never touches the target. Its menu adds Reveal
original, which selects the target where it lives.

- **Making one**: drag any chip (from the tree, a search result, a
  document) onto a person's folder, or use Make link in… on its menu.
  A drop onto a folder Datalib makes is refused.
- **Moving one**: dragging a link from one of the person's folders to
  another moves the link.
- **A link whose target is gone stays**, greyed, with the name it last
  had and "gone" on hover, until the person deletes it. Nothing
  removes it for them. This happens whenever a source is removed from
  the config, so it has to read well.
- **Cycles are harmless**: the tree reads a level only when it is
  opened, and anything that counts or walks the tree does not follow
  links.

### One name for a node

**A person's folder is named as every other node is:
`datalib:node/<uuid>`** (decided 2026-11-29). There is no `folder`
kind. A folder a source lists and a folder a person made are both data
nodes, told apart by where their row is, not by their name:

- `GET /applet/unified_grid_and_search_index/node/<uuid>`, which
  `/name/node/<uuid>` already asks, looks in `nodes` and then in the
  library store below; the applet that answers it is that store's one
  writer. A person's folder's uuid is minted at random, so it can
  never be one a render minted from upstream ids.
- **A link is a node too**, as a symlink is a file: its entry has a
  uuid, and opening `datalib:node/<link uuid>` opens what it points
  at.
- **The areas** (*Sources*, *Applets*, *Home*, *Manage* and what
  *Manage* holds) are nodes whose uuids are minted by the rule in
  [`entity_ids.md`](../entity_ids.md) from their keys, in Rust
  (`datalib_uri::library::Area`), the UI's copy generated from it; so a
  pin of *Manage* names `datalib:node/<uuid>` like any other.
- Sources, steps, contacts and documents keep the kinds they have
  (`group/`, `step/`, `contact/`, `doc/`): each is already one name for
  one thing, and opens its own card.

**A kind word before the uuid** (decided 2026-11-29). A `doc` name may already carry the page's title as words
before its uuid, which a reader skips (`datalib:doc/Ten-Forward-<uuid>`).
A `node` name would take the same, led by the node's kind:

```
datalib:node/folder-Work-<uuid>
datalib:node/slack-channel-bridge-<uuid>
datalib:node/<uuid>                       (the same node as either, if the uuid is)
```

- A reader takes the uuid at the end and skips the words; nothing
  checks them, so two spellings name one node and a wrong word opens
  the right thing.
- The copies that put a name on the clipboard write the words; a bare
  uuid is always read.
- The kind is the useful part: a node's kind never changes, so a kind
  word never goes stale, while its name can be renamed under the link.
- Not a path segment of its own (`node/folder/<uuid>`): that reads as
  something a reader must check and could find disagreeing with the
  store.
- Not a query (`node/<uuid>?kind=folder`): a query part is what a
  reader acts on, as `library=` picks the library; every reader takes
  only `library=<uuid>` there today, the desktop app's handler of
  links from other apps among them; and the words would trail the uuid,
  where a narrow view cuts them off. A query is kept for something a
  reader must act on before it can look the node up.
- Today's readers take a `node` name only as a bare uuid
  (`ui/src/uri.ts::parseNode`, `datalib_uri::Name::parse`), so they
  learn to skip the words, as `doc`'s `after_title` does, before any
  copy writes them.

### Where the arrangement is kept

Built (step 5) as **a store of its own under `datalib_curated/`**,
`datalib_curated/datalib_home/home.doltlite_db`, beside the contacts
and the annotations (`datalib/backend/home/README.md`).

- It is a person's work, which no step can rebuild, and resets never
  touch `datalib_curated/`.
- A doltlite store keeps each change as a commit, so Undo after a wrong
  drag is a revert.
- Agents read and change it through the same routes the UI does.

One table is enough, and it was made as small as a directory listing
(decided 2026-11-30: "as simple and efficient as possible"):

| column | |
|---|---|
| `uuid` | the entry's id: `datalib:node/<uuid>` |
| `parent_uuid` | its folder; null directly under *Home* |
| `name` | a folder's name, or a link's target's name when it was made, shown once the target is gone |
| `target` | the `datalib:` name a link points at; null for a folder |

A folder is an entry with no target, so there is no `kind`; a link's
`name` is what a `last_label` would have held; and there is no
`sort_key`: a folder lists its folders, then its links, each by name,
as a file manager does.

Its one writer is the grid-and-search applet, which already
answers `/places`, so that one route can answer "the children of this
node" for every kind (step 3 below). The alternatives, and why not:

- **A `folder` field on `[[groups]]`**: the config is the pipeline's,
  it can only place sources (not links to channels or documents), and
  every group entry would grow a display field.
- **`system/ui-state/`**: opaque JSON the server never reads inside,
  no history, and a window's layout is a different thing from a
  library's arrangement.

## 4. Pin any node

The sidebar already pins cards. A pinned node is a pinned tab showing
the Library card **rooted at that node**:
`libraryTreeView({ root: "datalib:node/<uuid>" })`. The node's menu
gets Pin to sidebar; the tab's existing pin icon unpins it.

- Pinning *Work* gives a sidebar entry that opens to the Work folder as
  a tree, with the pane beside it.
- The default pins become Dashboard, Search, Library (whole), *Manage*
  and *Applets › Contacts*. Contacts is already a Library node, so its
  pin is the same move, and it keeps Contacts one click away now that
  it is a level down.
- Nothing new is stored: the pin is a tab in `layout.json`, as now.

The sidebar's own containers (Put in a new container) arrange **views**,
per window; the Library's folders arrange **data**, once per library
and seen by every window and agent. Keeping those two apart is
deliberate; pinning is the bridge between them.

## Order of work

Each step is one PR and is useful alone.

1. **Status on chips** (§1): the Status column's marks and tones on
   every source and step chip, the problem counts, and the worst-step
   rule for a group.
2. **The full menu on every group chip** (the tree's menu equals the
   Sources row's). Small, and removes the mismatch seen above.
3. **One route for a node's children**, for every kind (an applet, a
   label, a source and its steps, a place, Manage), replacing the four
   reads the card puts together. Folders need it: an arranged entry and
   a generated one sit in the same level. Built for the kinds the tree
   has now (the top, Contacts, a label, a source's top, a place):
   `GET /applet/unified_grid_and_search_index/library/children`
   (`applets/src/unified_grid_and_search_index/library.rs`), which reads
   the config, the contacts store and the index, and the tree shows what
   it did before. A source's steps, the areas and Manage are added to it
   in step 4; a chip's status is still the chip's own to ask for.
4. **The Manage area** (§2), its pane the Sources table; the Sources
   pin moves to it. Built, but for the pin: the top is *Sources*,
   *Applets* and *Manage*, and the tree opens on *Sources* the first
   time; a source's steps lead its places, each its step chip named as
   the Sources table names it; *Applets* holds *Contacts* and *Time
   series* where the config runs their applets; *Manage* holds the
   Sources table, the comparisons, the indexes, every applet, the
   Packages dialog and `config.toml`. Picking a node shows its card:
   a source its source card, a step that card's Sync tab at its
   section (`library.ts::paneSource`). Left for later:
   - **The Sources pin** moves with step 6, since a pin of *Manage* is
     `libraryTreeView({ root })`, which step 6 adds.
   - ***Home*** comes with step 5's folders; empty, it would only be a
     node that never opens.
   - **An applet under *Manage › Applets*** is its id as plain text:
     `datalib:step/` names no applet, so it has no chip, no status and
     no menu, and its pane is its screen where it has one. The Sources
     table still shows an applet's state. A `datalib:applet/` name, or
     the step name taking applets, would give it all three.
   - **A package's applets** are under *Manage › Applets* but not
     under *Applets*: which applets have a screen is a table in
     `library.rs` (`SCREENS`), kept with
     `cardSources.ts::appletBrowseSource`, and nothing yet tells the
     route which card a package's applet opens.
5. **Folders and links** (§3): the store, its routes, *Home*, the
   menu items, drag and drop (check what `vs-tree`'s vendored drag support gives
   first), and a test that a link to a place survives a re-render.
   Built: the store (`datalib/backend/home/`), `POST
   /library/folder`, `/link`, `/rename`, `/move` and `/remove` on the
   grid applet, *Home* at the top between *Applets* and *Manage*, a
   link opening onto what lies under what it names and marked gone
   when that is, New folder…, Rename…, Remove and *Add a link to Home*
   on the tree's menu, and dragging (upstream's own drag and drop,
   passed through `<vs-tree>`'s `dragAndDrop`) to move Home's own
   entries or link anything with a name, a chip from a document
   included. The TNG fixture checks a Home store in, and the curated
   overlay test finds each of its links' places on a root rendered
   afresh. Left for later:
   - **Undo.** Removing a folder with anything in it asks first
     instead; each change is a commit, so Undo is a revert when it
     comes.
   - ***Make link in…* and *Reveal original*.** *Add a link to Home*
     and a drag do the first; the second waits for step 6's `root`.
   - **A folder's own name opens nothing.** `datalib:node/<uuid>`
     names a folder or a link, and the tree opens it, but `GET
     /node/<uuid>` answers only the index's nodes, so
     `/name/node/<folder uuid>` finds nothing. Step 6, which pins a
     node by that name, needs it.
   - **The areas have no uuids yet**, so a link to *Sources* or
     *Manage* cannot be made; step 6 mints them.
   - **A link to a contact or a contact label**: Home takes them as
     soon as each has a `datalib:` name the store's `Target` reads.
6. **Pin a node** (§4): `libraryTreeView` takes a `root`. Built: `root`
   is any node's `datalib:` name, a source's, an applet's or a node's;
   each area Datalib makes is named `datalib:node/<uuid>` like any
   other (see the cleanup after step 7), can be linked from *Home*, and
   opens from a `/name/node/` address. The route answers each node's
   `name` and, at `GET /library/node`, a node itself. *Pin to sidebar*
   is on the tree's menu; the default pins are the Dashboard, Search,
   *Manage* (whose own card is now the Sources table, which "Open
   Sources" shows), *Contacts* and the whole Library. Pins count by
   position (`pinsGiven`), so a layout that already had the Sources and
   Contacts cards pinned keeps them and is given the Library; a new one
   gets *Manage* and *Contacts* as Library nodes. *Reveal original*
   came with step 7.
7. **Later**: a folder as a search scope (`in:Work` searches every
   source a link in it names); folders Datalib makes from a saved
   search (§"Questions"). The first part is built: *Reveal original*,
   named *Show in canonical location* (Finder says "Show Original",
   Lightroom "Go to Folder in Library", `realpath(3)` the "canonicalized
   absolute pathname"), on any source's, step's, node's or document's
   chip, over `GET /library/path`, which answers a node's one place in
   the tree and follows a link of *Home* to what it names. Next:
   `in:<folder>` is everything under each node the folder's links
   resolve to, never a refiling, as a symlink is resolved rather than
   copied. How a search reads everything under a node is below; a path
   on every row, decided on 2026-11-30, waits on a measurement. `in:`
   is already the search's other spelling of `label:` (Gmail's
   `in:sent`), so a folder's scope
   joins that key rather than taking it over; how is
   `annotations.md` (deleted; in git history) § "Searching". A
   source's own filings (an
   email thread under each of its labels) are links of the same kind
   and resolve the same way. Folders filled from a saved search stay
   "Not now".

   **Everything under a node: a walk of the tree first, a stored path
   only if the walk is too slow (2026-12-03).** Several searches ask
   for every row under a node, at any depth:
   - `in:<folder>`, here;
   - a label's filings, in `annotations.md` (deleted; in git history) step 5;
   - the name keys (`channel:bridge`) and `datalib_node_id:`, in
     `containers_as_nodes.md` (deleted; in git history) step 4.

   `at:` does not answer them: it reads only the rows directly under a
   node (`place_uuid`, `unified_grid_and_search_index/src/at_node.rs`).

   1. **The walk.** Each row of `data_nodes` names its parent in
      `parent_uuid`; that is an adjacency list. One statement answers
      "everything under these nodes":
      1. find the starting nodes (by uuid, or by name and kind);
      2. `WITH RECURSIVE` from them down `data_nodes.parent_uuid`,
         through an index `data_nodes_by_parent (parent_uuid, uuid)`,
         to every node below them;
      3. keep the grid rows that are one of those nodes, or whose
         `parent_uuid` is one, through an index `grid_rows_by_parent
         (parent_uuid, touched_at_utc, is_document, uuid, source_id)`.

      Every node is a grid row and every other row's parent is a node,
      so step 3 misses nothing. `in:<folder>` starts from every node
      its links name; a link to a source adds that `source_id`. The
      search keys `channel:`, `subject:` and `datalib_node_id:` are
      built this way (`unified_grid_and_search_index/src/under_node.rs`,
      #2241):

      ```sql
      WITH RECURSIVE below(uuid) AS (
        SELECT uuid FROM data_nodes WHERE name = ? AND search_key = 'channel'
        UNION
        SELECT c.uuid FROM data_nodes c JOIN below ON c.parent_uuid = below.uuid
      )
      -- the rows under it: the starting nodes' own rows, and every row
      -- whose parent is one of the nodes found
      ```

      `UNION`, over the uuid alone, also makes the walk end on a cycle
      of parents: each node comes out of it once. `UNION ALL`, or a
      `depth` column beside the uuid, would loop forever on one.
   2. **Why not store a path on every row first.** Lightroom's catalog
      keeps on each keyword the ids of the keywords above it, so
      everything under one is a prefix of a text column, one range of
      an index. The same could be done here (point 5). Three reasons
      to start without it:
      - **It is a second copy of the tree.** `parent_uuid` already says
        where every row sits; a path says the same thing again, and the
        index has to keep it in step on every load, every deletion and
        every move upstream. Code that misses one case (a node moved
        while its documents were not re-rendered, say) leaves rows whose
        path still names the old place. A search under the new place
        then returns fewer rows than it should, with no error, and
        nothing a person sees says that rows are missing. The walk
        reads `parent_uuid` itself, so there is nothing to fall out of
        step.
      - **It costs a re-render.** A path is a new `GridRow` field, which
        changes every render store's shape (`grid_rows.md` §"Adding a
        column"), so every source renders again once on upgrade.
      - **It is faster by a constant, not by kind.** Both ways read
        every row under the node and then sort them newest first; the
        path saves the walk's one index lookup per node. Measured on a
        synthetic plain-SQLite index of 930,000 rows, one channel
        holding 300,000 of them in 20,000 threads: newest 50 under the
        channel took 90 ms by the walk and 21 ms by the path, and the
        count 66 ms and 10 ms.
   3. **Measure the walk where it is weakest before deciding.** The
      walk costs one lookup per node below the start, and every
      document is a node, so it costs most where each document has few
      rows: a Lightroom or PDF folder has one row per node, email about
      two, a chat channel about fifteen.

      **Measured 2026-12-03** on a synthetic index of 1.2 million rows
      in a cloud container, through `DoltRepo::ordered_uuids` (what the
      grid runs, which returns every uuid in order) and a `count(*)`,
      each the best of three. Each node holds about 300,000 rows. `at:`
      reads the same rows off one index with no walk, so it is what
      listing them costs at best:

      | node | `at:` listing | walk listing | walk count | path listing | path count |
      |---|---|---|---|---|---|
      | chat channel, 15 rows a node | 1.5 s | 2.5 s | 0.16 s | 2.7 s | 0.23 s |
      | email mailbox, 2 rows a node | 1.8 s | 3.0 s | 0.46 s | 2.8 s | 0.32 s |
      | photo folder, 1 row a node | 1.5 s | 3.5 s | 0.85 s | 2.6 s | 0.25 s |

      The walk's columns are for the walk as `under_node.rs` runs it;
      the path's, for a stored path over the same rows. Timings moved by up to a
      third from one run to the next. What they show:
      - **Listing every row under a large node is slow however the rows
        are found.** `ordered_uuids` sorts and returns all 300,000
        uuids, which takes 1.5 s off a single index. The walk adds
        about 1 to 2 s to that; a path would add about 1 s. Making a
        large listing fast means not listing every uuid, which is a
        question for the grid's listing, not for the walk.
      - **The path wins on counts where nodes hold one row each**:
        0.25 s against 0.85 s for the photo folder. Where nodes hold
        fifteen, the walk is as fast or faster.
      - **The walk must be built once.** A first version's clause was
        `uuid IN (walk) OR parent_uuid IN (walk)`, and SQLite built the
        walk once for each side. Every node below the start has its
        parent in the walk, so `uuid IN (the starting nodes) OR
        parent_uuid IN (walk)` finds the same rows with one walk, which
        is how `under_node.rs` writes it. That halved the count for
        email and photos (0.84 s to 0.46 s, 1.71 s to 0.85 s) and cut
        the listing by up to a fifth.

      **The bar**, on a large real library as `search.md`
      §"Measuring" measures it: listing everything under the largest
      node of each source costs at most twice what `at:` costs for the
      same rows, and the count stays under a second. A fixed time for
      the listing is no bar while listing the same rows off one index
      already takes over a second. On the synthetic index the photo
      folder misses it: its walk listing is 2.3 times its `at:` listing.
   4. **If the walk meets the bar, nothing more is built.** The path
      below stays a design.
   5. **If it does not, the path replaces the walk's clause in
      `under_node.rs`**, and nothing else changes: the keys, the
      starting nodes and `in:` stay as they are. Its design:
      - **A node's path** is its parent's path, then a number the index
        gives the node, in base62 (`0-9A-Za-z`, which is also ASCII
        order), then `/`. The top of a source is `/`. A row's `path` is
        its parent node's path.
      - **Everything under node N** is one range: from N's path up to
        N's path with its last `/` changed to `0`, since `/` sorts just
        before `0`. A sibling whose number starts with N's falls after
        the end. Written as that range, never `LIKE`, which ignores
        case where base62 does not.
      - **Stored in the grid index only**: a table `node_paths (number
        INTEGER PRIMARY KEY AUTOINCREMENT, uuid UNIQUE, path)` and a
        `path` field on `GridRow`, filled by the index as `source_id`
        is, with an index `grid_rows_by_path` shaped like
        `grid_rows_by_parent`.
      - **Numbers never leave the index**: they follow the order the
        index first saw each node, so a rebuilt index numbers
        differently. Links, saved searches and URLs keep uuids;
        `store_diff` compares a path by the uuids it names.
      - **Filled** in `nodes::rewrite_touched`, after each source's
        load and in the same transaction. A node whose path changed
        rewrites everything under its old range with one statement per
        table.
      - **Checked against the walk**: a test over the TNG library
        asserts that, for every node, the range and the walk find the
        same rows. That test is what keeps the second copy honest.

   **Cleanup after a review (2026-11-30).** One way to name a node:
   the tree's three routes take and answer only `datalib:` names, and a
   route-only spelling (`source:<id>`, `contacts:label:<label>`) is a
   400 that says how to name one. `datalib_uri::Name` reads and writes
   `group`, `step` and `applet` names too, the one reader of them in
   Rust (`datalib_columns::Entity` is gone), and `ui/src/uri.ts` the
   same, over shared fixtures. The areas' uuids are minted in Rust and
   generated for the UI (no build had released the step-6 uuids, so
   none was kept). A label a person gave contacts is a node,
   `datalib:node/<uuid>` minted from the label by the contacts crate,
   placed under the contacts applet's node. The grid applet reads the
   labels from the contacts store itself, read-only, as `datalib-http`
   reads the mutes: decided 2026-11-30 that this is fine while we own
   both applets. The question comes back when an applet we do not own (a
   package's) wants to place nodes: then either the UI asks each node's
   owner for its children, or `datalib-http` asks the applets for the
   tree. The tree's rows are ided by
   the names from its top down to them, as a file's path is. A node
   with no name is labelled by one function wherever it is shown. A second
   review's leftovers: `GET /places` and `/sources_with_places` are
   retired for the tree route; a node card takes its node by name, and
   reads the bare uuid or `source:<id>` a layout saved by 0.56–0.58
   holds; a contacts label is still keyed by its text, for now, since
   labels are to move to an Annotations applet, with ids of their own
   (`annotations.md` (deleted; in git history)); the order a
   `datalib:node/` uuid is looked up in, and its cost, is written at
   `library.rs::kept`.

8. **A source's data apart from its config and state** (§2, decided
   2026-11-30): *Data*, the area that was *Sources*, holds each
   source's data node, opening on its
   places and drawn as its group's chip; *Manage › Sources* opens on
   the groups, each on its steps; a source's group and steps answer
   their place under *Manage* at `GET /library/path`, and its places
   theirs under its data node.

## Questions

Settled on 2026-11-28:

- the Status column takes the worst-step rule;
- status shows on every source and step chip, to be tried;
- a source's steps are its children;
- one route answers a node's children;
- a folder is made by Datalib or by a person, never both, and a
  person's folder holds only links and folders (this replaces "drag
  moves a source, ⌥-drag links it", answered earlier the same day);
- a person's folder has a uuid and an editable name;
- the top level is Datalib's (*Sources*, *Applets*, *Home*,
  *Manage*); the person's folders are under *Home*, named for a Linux
  user's home directory;
- *Manage › Sources* is one node showing the table, for now;
- the Library is a pinned tab;
- applets a person opens are under a top-level *Applets*, *Contacts*
  among them.

Settled on 2026-11-29:

- a person's folder, a link and each area are named `datalib:node/<uuid>`,
  as a data node is; there is no `folder` kind;
- a chip's status mark is the Status column's, in `statusTone`'s
  colour;
- a `node` name carries its kind and name as words before the uuid,
  which a reader skips (`datalib:node/folder-Work-<uuid>`); not a path
  segment and not a query.

Settled on 2026-11-30:

- a source's data is apart from its config and state: the data under
  *Sources*, the group and its steps under *Manage › Sources*; this
  replaces "a source's steps are its children" and "*Manage › Sources*
  is one node";
- the data node shows a summary of the state, its group's chip;
- the top-level *Sources* is renamed *Data*, so that it and *Manage ›
  Sources* are not two nodes of one name holding different things. Its
  uuid stays the one minted from the key `sources`, which pins and links
  of *Home* already name.

Not now (decided 2026-11-28): a home for agents beside the person's;
folders Datalib fills from a saved search, grouped by column values.
Nothing here should rule either out.

Still open: nothing.
