# Chips: a link the app resolves, drawn as what it names

A **chip** is how Datalib shows something inline: a person, a node of the
Library's tree (a document, a channel, a source, a step), a date, a place,
a label. It has a name, a picture or a mark, and behind it a stable
identifier the app looks up to learn what that thing is *now*: the contact
a person linked, the name the config gives a group today, whether a step
is running. A chip is drawn the same in a rendered document, a grid cell
and the run log, with the same tooltip, right-click menu, double-click and
copied text.

What a document promises any viewer (the link a person is written as,
the `<time>` a date is, the `geo:` link a place is) is
[showing a rendered document in your app](../user/rendered_documents.md);
this page is how Datalib's own viewer keeps it, and where to start to add
a kind of chip or a place that draws them. What makes a *person* who
they are (handles, each source's record, the contacts app) is
[`contacts.md`](contacts.md).

## Words

| word | means |
|---|---|
| **entity** | what a chip names: a person (by a handle), a group, a step, a document, a node, a date, a place, a label |
| **chip link** | how a chip is written down: a markdown link with a title (below) |
| **entity URI** | the href, which names the entity (see [The link](#the-link)) |
| **resolver** | the one place in the page that asks the server what an entity is now, for one kind of entity |
| **producer** | whoever writes a chip down: a render writing markdown, or a server sending a node |

## The link

**A chip is a markdown link whose href the app knows how to resolve.**
In the markdown it is an ordinary link, so any markdown viewer shows a
named link with a tooltip; Datalib recognizes the href and draws a
chip. Nothing about how the chip looks is written down. The link
carries only what the producer knew when it wrote it:

```markdown
## [Will Riker](mailto:riker@enterprise.org "Will Riker <riker@enterprise.org>") <time …>…</time>
# [Beverly Crusher](datalib:contact_page/<page> "No address or full number")
```

- **text** — the name to show until the chip resolves: what the
  source showed for a person, the card's name for a contact's page.
- **href** — the entity URI.
- **title** — the hover any other viewer shows; Datalib shows a live
  tooltip instead.

The viewer makes a chip of three kinds of link in a document: a handle,
a contact's page (`datalib:contact_page/<page>`) and a place (`geo:`). A
`datalib:node/` link in a document stays a plain link; a node is a chip
where the app itself draws it, in a grid, the tree or a card.

The URI for each kind of handle, and the trust rule a viewer keeps, are
in [the document contract](../user/rendered_documents.md#a-person); every
`datalib:` name, who writes it and how the desktop app opens one are in
[`datalib/backend/uri/README.md`](../../datalib/backend/uri/README.md).
A group's or a step's name carries its config id as words
(`datalib:node/slack-ingest-<uuid>`, `library::group_name`,
`library::step_name`), and only the server writes one: the UI never
mints a uuid. So every answer that names a group or a step by its id
names its node beside it (a Sources row's `node`, a log line's
`group_node` and `step_node`, a Library child's `source_node`), and
where all the UI has is the id (a typed `source:slack`, a card's
arguments) it asks `entries`, below.

Two functions in `datalib_etl_render::message` write the links, so the
escaping lives in one place: `chip_link(shown, &handle)` for a person,
whose title is `Handle::describe`, and `entity_link(text, uri, title)`
for a contact's page. A record that names a person by handle alone stores
`blocks::by_handle`, and the page is drawn with the name on their card in
that source (`etl/render/src/card_names.rs`), or the handle's own value
with no card. `blocks::place` writes a place. `chipLinks.js` is
plain JavaScript and reads the same URIs itself (`handleFromUri`,
`uriFromHandle`, `contactFromUri`, `contactPageFromUri`); it and the Rust
are tested over the same cases.

## Drawing a chip

1. **Marking.** The viewer's markdown-it plugin (`chipLinks.js`, run by
   `renderDocument.ts` and by the render preview) gives an explicit
   link whose href names a handle `class="chip" data-handle="<handle>"`,
   and one naming a contact's page `class="chip" data-contact-page="<page>"`.
   A link `linkify` made from a bare address in running text is left
   alone, so a signature's address stays an address. The plugin signs
   each mark with a value fresh for that render, and the sanitizer
   (`sanitize.ts`) takes `class="chip"` and each of those attributes off
   anything not signed, so a body's own HTML cannot claim to be a chip.
2. **Asking.** The surface asks the resolver for that kind what each
   chip names ([Resolving](#resolving)).
3. **Drawing.** `drawChip(el, look)` in `contacts.ts` draws a chip from
   a `ChipLook`: its text, its aria label, its classes, its tooltip
   (`title`), and its lead — a photo if there is one, else a
   contact's initial in a disc, else a bundled mark for the icon token
   (`email`, `slack`), else a pipeline glyph (`step:ingest`). The lead
   is decoration: hidden from screen readers and not copied. A photo
   the browser cannot draw falls back to what the chip draws without
   one. A contact you made with no photo of its own shows the first
   one its handles' records have. The name is its own element
   (`.chip-text`), and a chip is never wider than what holds it: short
   of room, its name ends in "…" and the tooltip has it whole. In a
   wrapping row, such as a message header, it moves to a line of its
   own before it shrinks.

What goes into the look is each kind's own rule, pure and unit-tested:

- **A person** — `chipLook` and `chipTooltip` in `contacts.ts`: the
  contact's name alone if a person linked one. Otherwise the name the
  document or row showed beside the address or number it points at, as a
  mail client writes a sender: `Will Riker <riker@enterprise.org>`,
  `Deanna Troi (+15550123456)` (see [Trust](#trust)). Where it showed no
  name, only the address or nothing at all (the search field, a suggestion
  to link a handle), the name is the best-ranked source's; with none, the
  chip is the address alone. An id a service minted (Slack, Discord,
  Signal, Notion, WhatsApp, Facebook, Google), `me` and an AI model carry
  no identifier beside the name: no reader checks such an id by eye, and
  the tooltip has it. A name that spells out an address or another handle
  the person does not hold is never shown; the chip shows its own
  identifier instead. Nor is a minted id shown as a name: an account whose
  only name is its id (a Slack user seen only in a reaction) is "Slack
  user" (`contacts.ts::namedFor`). A chip on a contact of yours is blue,
  and one that is not is grey, led by its kind's mark (`chip.css`). Every
  chip of the contact you marked *This is me* carries a small "me" after
  its name (`ChipLook.me`), which is decoration: no part of the name, the
  accessible label or a copy. An address several of your contacts share is
  still one chip, blue, named for them all ("Robert Picard & Marie
  Picard", "Robert Picard & 2 others") and led by its kind's mark, since
  no one photo is right; its tooltip lists them, and its double-click
  opens the address's own page. Which source's name ranks best is
  [`contacts.md`](contacts.md) §"Source contacts".
- **A group or a step** — `entityLook` and `entityTitle` in `entities.ts`:
  the name the config gives it now (a step is named under its group: "Work
  Slack · Ingest"), or the producer's until the answer lands; its type's
  mark or its phase's glyph; after the name its status, as the Status
  column marks it (`STATUS_GLYPHS`, the spinner for running); then its
  row's error and warning counts, less the muted ones, as the Sources
  table's red and amber pills. The words, when the status began and the
  counts are in the tooltip. A group's status is its worst step's
  (`config_model.md` § "What the Manage screen and the wizard make of
  it"). Where the context already names the group — a step's row under it
  in the Sources table, its section of the group's dashboard — the chip
  keeps the producer's short name ("Download") and the tooltip carries the
  whole one (`keepShown`, the grid's `chips.keepLabels`). Where a status
  and counts are drawn right beside the chip, as in the Dashboard's rows,
  the chip drops both (`quiet`).

`chip.css` is the one look. Each card that draws chips includes it in
its own root, since a card's shadow root and the document frame see no
page styles.

## Trust

**A chip never lets a link's text pass for whom its href names**;
[the contract](../user/rendered_documents.md#trust-the-href) says why.
A person chip on no contact of yours shows the name its link gave with
the address beside it, so a body's `[Picard](mailto:phisher@romulan.net)`
reads "Picard <phisher@romulan.net>", grey, on that document alone. On
a contact of yours it shows your contact's name, with "Shown here as
“Picard”" in its tooltip. A forged `From:` is the same case: it shows
on the forged message, beside the address it came from, and on no
other. Forging a link can only point at a real entity, which is what any link
already does.

## Resolving

`ui/src/cards/resolver.ts` is the one place the page asks what a chip
names. There is one `Resolver` per kind of entity, and every document
and grid in the page shares it:

- **`lookup(key)`** returns the answer so far and asks if nobody has.
  A surface calls it as it draws. Every question asked while one pass
  of drawing runs goes to the server as **one request**.
- **`ask(keys)`** asks and waits; a document's decorate pass uses it.
- **`subscribe(listener)`** tells a surface which keys' answers
  changed, so it redraws those chips and nothing else.
- **`dropAnswers(keys)`** drops answers after an edit made in this
  page, so every surface draws them again. An answer to a question asked before
  the edit is thrown away when it lands.
- **`isAbsent(key)`** says the server answered with nothing for the
  key: it names nothing in this library. Such a key is not asked about
  again on the next draw, only on a `revalidate`, and subscribers are
  told when a key becomes absent, so a chip can say so.
- **`revalidate()`** asks again about everything held, absent keys
  included, keeping each old answer drawn until its new one arrives,
  and tells subscribers only about answers that changed or vanished. That is how a chip
  follows something that moves on its own without flickering. A question
  already out may have been answered before whatever prompted this, so
  it is asked once more when it lands; `ask` waits for that answer too.

There are six instances: three in this table, three below it.

| | `people` (`contacts.ts`) | `entities` (`entities.ts`) | `nodes` (`nodeChip.ts`) |
|---|---|---|---|
| keyed by | handle (`email:…`) | the group's or step's node name | `datalib:node/<uuid>` |
| asks | the unified grid and search index's `POST /people` and the contacts app's `POST /resolve`, each through a `Resolver` of its own: a handle has an answer once both have one | datalib-http's `POST /api/entities` (`manage::post_entities`, from the rows the Manage table reads) | the unified grid and search index's `POST /library/nodes`, at most 500 names a request |
| answer | each source's record of the person, and the contact a person made | label, icon token, detail, status, and its row of the Sources table (`row`), whose actions are its menu | what the Library tree draws a node as: its name, kind, source's mark, document, author, who it is named after, and whether it is a group or a step ([`docs/user/applets.md`](../user/applets.md#the-library-tree)) |
| goes stale when | a person edits a contact (create, link, unlink, no longer works): in this page the call drops the answers for the handles it changed (`dropAnswers`); from anywhere else — another window, an agent — the contacts app's commit reaches every page as a `curated` frame, on which `people` and `contactsById` revalidate (`movesPeople`). Both ask the contacts app alone: the index knows no contacts. The index is asked again when a sync moves it, at most every 30 s (`ASK_INDEX_EVERY_MS`), since that asks about everyone drawn so far, and on a resync | a sync moves a status, or the config changes: `entities` follows the live connection and revalidates on the frames `movesEntities` names — a config change at once, the Manage rows moving at most every 5 s (`REVALIDATE_EVERY_MS`), since each answer counts every step's problems — and on a resync | a render moves the index, the config changes, or a person changes *Bookmarks* or a label: `nodes` revalidates on the frames `movesNodes` names, and on a resync |

`entries` (`entities.ts`) asks the same route for a group or a step
by its config id (`{"groups": […], "steps": […]}`) and gets the same
answers, keyed `group/<id>` and `step/<id>`; its `row.node` is the
node's name. A chip drawn from an id (`entryCell`, `EntityChip`'s
`entry`) is the node's chip once that answer lands. Which group or step
a node is, `entryOf`, is read off either resolver's answer, never off
the name.

`contactsById` (`contacts.ts`) is keyed by a contact's id
(`from:contact:<id>`), asks the contacts app's `GET /contact/{id}`, and
revalidates after every contact edit and whenever `people` does. `contactPages` (`contactPages.ts`)
is keyed by a contact source's page and asks `POST /people`'s `pages`
([A contact's page](#a-contacts-page)). What its chip shows moves with
`people`'s answers about the card's numbers (`movesPages`), and it
revalidates on the frames `people` does, so a page with no card yet is
asked about again once a sync can have written one.

Why the viewer joins this itself rather than the producer sending
finished chips: a contact a person linked and a step's status are live
state that moves while the row does not. The producer still resolves
what only it can (the name a source showed, the name the config gives a
group). Joining where the state is live is what lets one link made in a
document redraw every grid already open beside it. It is the one join
the viewer does.

## In a grid

A grid draws a chip from an `identity` typed cell,
`{id, label, icon, detail, entity}`:

- **A person**: the cell's `id` is the handle as a URI and its `label`
  the name the source showed. One whose `id` is a
  `datalib:contact_page/` or a `datalib:contact/` URI is drawn as that
  page's ([below](#a-contacts-page)) or that contact's chip when the
  grid is given `chips.page` or `chips.contact`. An `id` that is none of
  these is drawn as plain text.
- **Several people**: an `identities` cell holds a list, each drawn as
  above. In a search's Name column a conversation named by its people is
  a chip for each; the search list titles a result by the same people
  (`contacts.ts::peopleTitle`), one person's chip or one pill with their
  photos overlapping and each name a chip of its own.
- **A group or a step**: the cell's `entity` is its node's name,
  *beside* a bare `id`, and its `group` or `step` says which entry of
  the config it is. The id stays bare because other code keys on it: the
  document view stores a source's "always load images" setting under
  the Source cell's id.
- **A node** (a document, a row in one, a place): the cell's `entity`
  is its `datalib:node/<uuid>`, its `label` a name to draw until `nodes`
  answers, and its `icon` and
  `detail` its source's mark and name. `nodeChip.ts::nodeCell` draws it
  whether or not the grid resolves chips (§"A node").
- **A date**: a `datetime` cell (the search grid's Touched, Created
  and Modified) is the date chip a document draws (§"A date"), through
  `cellRenderers.ts::renderDateTime`; a value it cannot read stays
  text. Every grid draws its cells again when the status bar's clock
  changes, so the chip moves with it. A column too narrow for the whole
  date shows `2369-04-14 12:05`, then `2369-04-14`
  (`dates.ts::fittingDateCell`, chosen by a container query in
  `chip.css`); the text a copy or a screen reader gets stays whole.
  The log's Time column is the same chip to the millisecond,
  `2026-09-22 14:07:47.190` (`dates.ts::millisDateCell`), which a
  narrow column cuts from the left so the seconds stay.

The applet builds the search's cells in `columns.rs`; `typedColumns.ts`
draws them through `chipCell` or `entityCell` when given its `chips`
option, and `GridCard` redraws a column when `people`, `entities` or
`nodes` says an answer changed. A right-click acts on the chip it landed
on, so each chip in a cell of several has its own menu. `TableGrid` takes
the option too: a double-click on a chip there opens its card
(`openCard`) instead of the cell's in-place edit, and its right-click is
still the row's menu. In every grid a single click on a chip selects
its row, as a click anywhere else in the row does; the chip's href is
stopped on the grid's box, after the grid has selected the row, because
SlickGrid selects nothing for a click already `preventDefault`ed. In the
Sources table the Name cell is a chip, so a group is renamed from the
row's menu (Rename…), the one way that cell's editor opens
(`canEditCell`).

## In a card's own template

`EntityChip.ce.vue` draws a group or step chip where no grid or document
does: the Dashboard's sections, a source's card, the toolbar's menus. It
looks the entity up in `entities`, redraws when the answer moves, and
takes its double-click and right-click from `chipActions`. A single click
does nothing and goes no further, so a chip inside a clickable row
(Latest activity) is not a click on the row. The place hands it
`openCard`, and may add menu entries ahead of the chip's own (`extra`):
the log-line card's "Keep only this group" narrows the log beside it.

A card that uses it lists it, `ChipMenu` and `chip.css` in its
`styleSources`. The toolbar is outside every card, so a component there
puts their styles in the document (`documentStyles.ts::adoptStyles`) and
imports `chip.css`.

## In an applet's card

A component an applet contributes has none of the app's code, so the app
mounts its card through `appletChips.ts::withChips`, which draws two
things the card writes as the chips a document has, with the same clicks,
drag and menu:

- **a date**, `<time datetime="…">`, which then follows the clock, as the
  photo card's Taken does. A `datetime` the chip cannot read stays as
  written;
- **a person**, a link whose href names a handle
  (`<a href="datalib:handle/lightroom/<uuid>">Deanna Troi</a>`), which
  then follows your contacts. The photo card writes one for each person
  tagged in a photo, in its People row and under the box on their face.

## In the Library tree and the breadcrumbs

The breadcrumbs over a tab's view are where the view lives in the
Library: the nodes `GET /library/path` answers for the view's
`datalib:` name (`library.ts::treeNameOf`), then the view itself.

**The Library card and the breadcrumbs** draw each node through
`nodeChip.ts::treeChipCell`: a group or a step as its own chip, any other
node as a node's. A chip there takes a
chip's double-click and right-click. What only the Library makes (an
area, an applet, a label) is words, and in the breadcrumbs a
click on one goes to it. The tree is inside `<vs-tree>`'s shadow root,
so its chips go in through the tree's `renderLabel` and `extraCss`, and
`ChipMenu` listens for Escape on the window in the capture phase, since
the tree takes the key for itself.

## In the search field

The search field (`ui/src/search/`) draws the value of a term whose key
names a source, a group or a step (`source:slack`, the log's
`step:slack/ingest`) as that entity's chip, and a person key's value
that is a handle (`from:email:riker@enterprise.org`) as the person's
chip, one that names a contact (`from:contact:<id>`) as the
contact's, and an `at:` or `under:` value that ends in a uuid
(`queryText.ts::chipFor`, reading it as the search does) as that node's
chip, in the text where it was typed; its menu draws the values it
offers the same way. A uuid no node of this library has (`nodes` says
it is absent) is drawn as typed and struck through, "Not in this
library" on hover (`absentNodeLook`): the search finds nothing under
it, and the chip is what says why. The chip is a CodeMirror widget, resolved as any
other; the query text under it is unchanged.

Its clicks are a text field's: a click selects the chip whole, and a
double-click opens it as text to edit, the one place a double-click
does not open what the chip names. The right-click menu is the field's
(Edit as text, Exclude) followed by the chip's own
(`ui/src/search/chipMenu.ts`).

## A contact's page

A card may hold no handle: only a number with no country code, or no way
to reach the person at all. Its person is then named by the card's own
page, `datalib:contact_page/<page>`, which `datalib_contact_schema`
writes (the page itself is `datalib:node/<page>`): in the page's heading, the grid's Contact and Name cells and
the search list's title. `contactPages.ts` resolves the page
(`POST /people`'s `pages`) and draws the chip grey, under the card's
name, or as your contact's where its number is the only one a source
knows with the same digits and is on that contact. In a document it
never shows the link's own text ([Trust](#trust)). Its double-click
opens the person's page, and its menu copies the name and adds them.

## A node

**Every node is a chip by its title**, named by its
`datalib:node/<uuid>` (`ui/src/cards/nodeChip.ts`): a workspace, a
channel in it, a thread in that, a message in the thread; a folder, a
page. A group or a step of the config is a node too, drawn as its own
chip. There is one kind of node chip, `a.chip[data-node]`, drawn by
`nodeCell` wherever a node is shown; a node that opens as a document
carries the document's uuid beside it, as `data-node-doc`.

**Its title comes from `nodes`** ([Resolving](#resolving)): its name, or
for a node with none, the first line of its text, cut to a heading's
length, else its kind. A producer sends a name with the cell, which is
drawn until `nodes` answers.

A conversation with no name of its own is titled by its people: its
source names it by their handles (a Messages chat is stored under the
number it is with), and who those are is live state. Its answer carries
who it is named after, the most active first, and its chip asks `people`
about each handle as it draws: it is titled by each one's name, your
contact's where they are on one, else a source's
(`nodeChip.ts::nodeTitle`), and led by the photo of the one person when
there is one. It draws again when an answer changes.

**Every place that names a node calls it this one title** (`titleOfNode`,
`useNodeTitle`): its chip, a document card's title bar and tab, a node
card's title, the toolbar's "in …" pill, and the in-cell "Keep only" of a
grid. A document's own heading (`<h1 class="page-title">`) is the name its
source stored, and the document card draws a conversation's again as its
people's chips (`nodeChip.ts::decoratePageTitle`).

- **look**: its title, led by the face of the one person it is named
  after, else of whoever wrote it, else by its source's mark; on hover
  its title, the name the index gives it when that differs, what it is,
  who wrote it and its URI. What it copies is its title.
- **double-click**: asks the index what the node is
  (`router/cardOfName.ts`): a page opens as its document's card, a message
  in one as the document at that message, a page with pages below it as
  its node card led by the page, any other node of a source's tree as its
  node card (`nodeView`, a search of it and everything under it), and
  a group or a step as its card. A node only the Library makes (a
  person's label) is shown where it lives, and a
  name this library has no node for opens nothing and says so. The
  router opens a `datalib:` name's address the same way. In a
  search's table the chip of the row's own document opens beside the
  table at the row's own section, as double-clicking the row does. On the
  red or amber count in a group's or a step's chip, it opens the search
  that lists those problems (`cards/problems.ts`).
- **right-click**: Open “<title>”; *Show in canonical location*; Copy
  ID (the uuid), the title, or Copy title and link, a link as rich text
  and `Captain's log (datalib:node/<uuid>?library=<id>)` as plain; then
  *Annotate…*. The rest of a document's title-bar menu (`documentMenu.ts`)
  needs the document itself, which a chip does not hold.
- **drag**: it drags as a link, with no search (`chipDragQuery`).

## A date

**Every `<time>` in a document is a chip too** ([the
contract](../user/rendered_documents.md#a-time)): `decorateDates` in
`ui/src/cards/dates.ts` draws each `<time>` whose `datetime` it can read
as a chip. Its value is the whole of what it names, so there is no URI and
no resolver; the `<time>` element is the chip link. `dates.ts` is the one
formatter, and the rules are pure functions over the parsed stamp and the
**time view**.

**The clock in the status bar sets the time view** for every stamp in
the app (`ui/src/config/timeView.ts`, kept per browser): the zone, and
whether a date is written `Wed, Apr 15, 2026` or `2026-04-15`, on a 24-
or 12-hour clock. The zone is this computer's, **as written** (each
stamp in the offset its source wrote), UTC, or any named zone; the clock
shows the time now in it, outlined when it is not this computer's. Under
"as written", a stamp with no offset of its own reads as this computer
does, and so does one in `Z` (or the older `-00:00`), whose clock is
unknown; any other zone reads every stamp in that zone (`parseStamp` in
`dates.ts`, `parseInstant` in `timeView.ts`). Anything that formats a
stamp goes through `timeView.ts`, and anything that draws one into the
page (a grid, a document, the search field, a chat's divider for each
day, `decorateChatDays`) draws it again when the view changes.

- **text**: the instant in the view's zone, `Wed, Apr 15, 2026, 12:05`;
  a day, `Wed, Apr 15, 2026`, the same day wherever it is read.
- **hover**: the instant to the second in the view's zone, the same in
  UTC, the clock the source wrote it in when that is neither, and how
  long ago.
- **copy**: the text with its zone, `Wed, Apr 15, 2026, 12:05 GMT+2`, and
  a plain `<time datetime>` as HTML, so a paste names the same instant.
- **right-click**: copy it as shown or as written (`datetime`);
  everything on its day in the view's zone; everything before it or
  after it. The search reads a bare day as midnight on the machine that
  runs it, so the day is `after:<day> before:<next day>` only while the
  view is this computer's zone, and otherwise its two midnights with
  their offsets (`after:2026-04-16T00:00:00+02:00
  before:2026-04-17T00:00:00+02:00`).
- **double-click**: a search card for its day.

**T0 draws every date from one instant.** "Use as T0" on an instant's
menu, or "Set T0…" in the clock's menu (`timeView.ts::instantOfInput`),
sets the time view's `t0`. Every date chip that names an instant
(`dateText`) then shows its distance from T0 to the millisecond, earlier
ones negative and the zero units in front dropped: `0.000`, `+1.250`,
`-4:05.000`, `-3d 04:05:06.789`, `+343y 075d 00:23:24.454`, a year being
a calendar year (`timeView.ts::sinceT0`). A column of them is
right-justified so the units line up. A day stays a day, since it names
no instant; the hover, the copy and a chip's name in a menu stay the
date, since a distance from T0 means nothing pasted elsewhere. The clock
shows `T0=2026-10-26 09:21:57.190` in the view's zone in place of the
time now, with a × beside it. Every chart's time axis counts from T0 too
(`docs/dev/cards.md` §"Charts").

**A chip short of room ends in "…"** on the side `ChipLook.elide`
names: the right, except a log's stamp and any date from T0, whose
end is what tells two of them apart.

**A span is two dates read as one**, two `<time>`s in a
`<span class="time-range">`: where the end falls on the start's day in the
view's zone it shows its clock alone (`Fri, Sep 18, 2026, 19:00 – 22:00`),
and otherwise its own day (`rangeEndText`); from T0 each end is its own
distance.

**A date in a snippet reads the same.** A snippet or a node's preview is
plain words (`datalib_etl_render::blocks::words`), which hold each instant
as its stamp, and `dates.ts::datesInText` shows it as a chip's text would.
A day keeps the render's words: it reads the same in every zone.

**A date in the search field is one too.** A value of a key that takes
dates (`after:`, `before:`) that reads as a day or an instant is drawn
as the same chip in the text where it was typed (`queryText.ts::dateWords`).
Its clicks are a field chip's — one selects it, two open it as text — and
it has no menu there.

**Any chip in a document drags as its search.** `chipDragQuery` gives
what a chip stands for in a search bar — everything with a person or a
contact, a group's documents, a date's day, what is near a place — and the document puts it on
the drag as plain text, which the search field takes like anything
typed. A step names no search and drags as a link.

## A place

**Every place in a document is a chip too**, a link to a `geo:` URI
([the contract](../user/rendered_documents.md#a-place)). `decoratePlaces` in
`ui/src/cards/placeChip.ts` draws each `geo:` link whose coordinates it
can read as a chip, marked `data-geo="<lat>,<lon>"`. Like a date, its href
is the whole of where it is, so there is no resolver.

- **look**: a pin, then the name the link gave, or the coordinates
  where it gave none; the name and the coordinates on hover. A link's
  text is only what its writer called the place, so the coordinates are
  always there and everything the chip does goes by the href.
- **double-click**: the places map (`placesView({at, name})`), centred
  on it at street level with a red dot on it.
- **right-click**: Show on the map; copy its coordinates
  (`51.82, -0.09`) or its name; everything within 1 km
  (`near:51.82,-0.09,1km`).
- **drag**: that `near:` search.
- **click**: nothing, with a modifier too: a `geo:` href is never
  followed.

## A label

**Where a message is filed upstream is a chip too**, an email's labels
and mailboxes: each `<span class="msg-label">` of a message's header
(`datalib/backend/etl/chat-common/README.md` §"The message header").
`decorateLabels` in `ui/src/cards/labelChip.ts` marks each one a chip.
Like a date, its name is the whole of what it names, so there is no URI
and no resolver.

- **double-click**, and **drag** into a search bar: everything filed
  under it, `label:"Away team"`.
- **right-click**: copy its name; everything labelled with it.

## Clicks

| | a person | a group | a step |
|---|---|---|---|
| **click** | nothing (in a grid, it selects the row); with a modifier, a web, mail or phone link opens outside the app, as any link does | nothing (in a grid, it selects the row) | the same |
| **double-click** | the person card (`personView`): your contact and each source's record of them, the source the chip was seen in first | the source's card (`sourceView`), how it syncs | its group's card, scrolled to the step's section |
| **right-click** | `chipMenu`: open the person card; compose mail to an email address; copy the identifier, the name or both; everything with them (`with:`); *Add to a contact…*, which opens their page with the search box | `entityChipMenu`: open its card; then its Sources row's entries — Browse, Sync now or Stop, Turn off or on, Edit settings, Rename, history, Compare, step log, sync dashboard, reveal, copy path, Reset, Remove; then copy the id, the name or both | the same, for the step's row, which has no Rename |
| **hover** | the tooltip: who, the identifier, what each source calls them, their other handles | the tooltip: name and id, its type, its status | the same |
| **copy** | `Will Riker <riker@enterprise.org>` as text, a working `mailto:` link as HTML | `Work Slack (datalib:node/slack-<uuid>)`, and the link | the same |

**A click on a chip is safe**, so a person can click anywhere in a
document or a grid without looking first: what a chip opens is a
double-click away, and what changes anything is a menu entry or a
button. A `slack://` link goes nowhere, no click on a `datalib:` link
ever leaves the app (`externalLinks.ts`), and the mail app opens only
from the menu's Compose entry (`openExternal`).

**Every surface opens a chip through `openChip`**, by its card source
(`cardSources.ts`, which carries no components, so naming a card does
not load it). Opening a person's card this way also says so
(`justOpened`), and the card takes the keyboard, so that Enter on *Add
to contacts* adds them; a card opened by a link or a kept layout leaves
the keyboard alone.

**`ui/src/cards/chipActions.ts` is the one place a chip's clicks are
decided**: which chip a press landed on (`chipElAt`, `chipOf`), what its
double-click opens (`chipCardSource`), its menu (`chipMenuOf`, every
kind's entries in the one order `CHIP_ACTIONS` gives), and what each
entry does (`runChipAction`). A surface only draws the menu — the
floating `ChipMenu.ce.vue` over a document, a card or a grid's row, the
search field's tooltip — and hands it a `ChipHost` saying
what it can do there: open a card, search in place. The
search grid narrows its own query for "Everything with" and replaces it
for a group chip's own Browse; everywhere else both open a search
beside the card.

**A group or step chip's menu is its row of the Sources table**, built
as the right-click lands by the Sources table's own `rowMenu`
(`chipActions.ts::entityChipMenu`) from the `row` `/api/entities`
answers, less what the chip's own entries already are (Copy id; a
step's sync dashboard, which its open is). Until that answer lands, the
chip offers its own entries alone. An entry runs through `rowActions`
on rows read fresh at that moment, and says what it did in a toast.
Edit settings, Rename and Remove need the config's text and the Sources
card's own editors, so they open the Sources card, which does the entry
there: the source form, the Name cell's editor, the removal question
(`sourcesAsk.ts`). What to do is held in the page's memory, never in
the card's source, so a link can open the Sources card but never start
one of these (`cards.md` § "Card source").

**The menu of a node, a contact and a contact's page has *Show in
canonical location*** after its first entry (`chipActions.ts::withLocate`).
It asks the browser to show the thing where it lives
(`surface.ts::locate`), which publishes `library.reveal`: the Library
tree opens each node on the path `GET /library/path` answers and selects
the last, and when the thing is no row of the tree, the tab opens the
`open` that route answers. A person's chip has none: a handle can be on
several contacts, so it lives nowhere.

**Every chip's menu ends in *Annotate…*** where what it names can be
annotated: a person, a contact, a contact's page, a node
(`chipActions.ts::annotationTarget`). It opens the Annotations card on
the thing (`annotationsView({target, name})`). A date, a place and a
label a source gave have none.

## Adding a kind of chip

A new kind of *thing* in the library needs none of this: it is a node,
and has a chip already. A kind that is no node is these steps, in this
order:

1. **Its URI.** A standard scheme if one exists, else
   `datalib:<kind>/<id>`. Parse and write it on both sides
   (`datalib_uri::Name` and `ui/src/uri.ts`, and `chipLinks.js`, which
   reads its kinds itself), tested over the same cases, and admit a new
   scheme in `sanitize.ts`.
2. **Its resolver.** An endpoint that answers a batch of URIs, absent
   for one that names nothing, and a `Resolver` instance over it. Say
   what makes its answers go stale: an edit in this page (`dropAnswers`),
   or something that moves on its own (follow the live connection and
   `revalidate`).
3. **Its rules.** Its look, tooltip, menu and card source as pure
   functions, unit-tested; draw through `drawChip`.
4. **Where it appears.** A producer writes a chip link with `entity_link`,
   which `chipLinks.js` has to mark, or sends an identity cell with
   `entity`. Each surface that draws it decorates, subscribes and binds
   the menu ids.

A new kind of *handle* is a person and goes through
[`contacts.md`](contacts.md) §"Changing the rules" instead.

## Where it is tested

The URIs are tested over the same cases on both sides
(`uri-fixtures.json`, `handle_unittests`, `tests/chip_links.test.ts`).
Each `.ts` file named above has a `.test.ts` beside it, and
`chip-menu.spec.ts`, `grid-chips.spec.ts`, `contacts.spec.ts` and
`library.spec.ts` are the end-to-end specs.

## Not built

A system event as a chip ("Worf joined the channel"), which needs each
provider to carry the handle on its system events; a node chip's
"Everything in", a search `under:` it, and a search when one is dragged;
a node chip in a document; and the title bar's whole menu on a
document's chip.
