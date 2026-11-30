# Labels drawn as folders: one way to put a label on anything

*Proposal (2026-11-30). Step 1 is built (#2161); nothing else is. It
follows the Library tree plan ([`library_tree.md`](library_tree.md)),
whose *Home* it extends, and replaces where the contacts app keeps
labels.*

## The problem

1. **Only a contact or a handle can carry a label a person gives.** The
   contacts store keeps labels in its own `labels` table
   (`contacts/src/schema.rs`), keyed by the subject and the label's text.
   There is no way to label a document, a channel or a source.
2. **A label is its text.** The store keeps no id for one, so a label
   cannot be renamed: taking it off and putting it back under another
   spelling makes another label, and a link in *Home* to the old one
   shows as gone.
3. **A label lives inside one applet.** The Library tree lists contact
   labels under *Applets › Contacts* by reading the contacts store
   (`library.rs::label_counts`), so a label is the contacts app's, not
   the library's.

Thad wants one label he can apply to anything.

## The idea

**A label is a third kind of entry in *Home*, beside a folder and a
link.** It is drawn as a folder, and a person puts it wherever they want
it in *Home*, as they would a folder: at the top, in a folder, in a
folder inside that, or inside another label, as Gmail nests "Work ›
Clients". What is drawn under it is everything filed under it.

A label is not a folder, though, and a folder is not a label. *Home*
holds more than labels: a folder arranges things, and holds the links a
person put in it; a label says something about each thing filed under
it, and can be read from the thing's side ("this contact's labels") and
searched by.

What follows from that:

1. **A label has an id that is not its name.** Its uuid is minted once
   and never changes; its name is free text, editable. Renaming it, or
   moving it to another folder, keeps every link, pin, filing and search
   that names it, as a source's id is not its name (`AGENTS.md` § "A
   source's id is not its name").
2. **A label lives in exactly one place**, where the person put it. That
   passes the rule in *Containers as nodes* (a level only where each
   thing is in exactly one), and the nesting is the person's own, so
   nothing is imposed on them.
3. **A thing filed under a label is not in it.** One thing carries many
   labels, so no label is its parent: a filing is a link, and the thing
   still lives where it lives. Show in canonical location on a filed
   contact opens *Applets › Contacts*, never the label.
4. **Anything with a name can be filed**: a contact
   (`datalib:contact/<uuid>`), a handle (`mailto:…`), a document, a
   place, a source, a step. Those names are what step 1 built.
5. **A source's own labels stay the source's.** A Gmail label or an
   address book's group is upstream's, a place under its source; it
   cannot be moved into *Home*. A link of *Home* can still name one, and
   a person's label can share its name (§"The TNG duplicate").

## What is stored

*Home*'s store (`datalib/backend/home/README.md`) keeps one table,
`entries`, of folders and links. A label and a filing go in the same
table, so moving, renaming, removing and the tree's listing stay one
piece of code:

| `entries` column | a folder | a link | a label | a filing |
| --- | --- | --- | --- | --- |
| `kind` (new) | `folder` | `link` | `label` | `link` |
| `parent_uuid` | a folder or a label, or null | a folder, or null | a folder or a label, or null | the label |
| `name` | its name | what its target was called | its name | what its target was called |
| `target` | null | what it names | null | what it names |

A link whose parent is a label is a filing. Dropping a thing onto a
folder links it there; dropping it onto a label files it. A label lists
the labels in it first, then its filings, each by name.

A filing carries what a contacts label row carries today, in new columns
null on every other entry:

| field | what it says |
| --- | --- |
| `decided_how` | a person or an agent |
| `agent`, `reason`, `confidence`, `run` | an agent's suggestion and why |
| `reviewed_at_utc` | a person has had their say on an agent's filing; one not yet reviewed is a suggestion, drawn as today's are |
| `turned_down` | a person said no; the filing stays so the agent does not suggest it again, and it is in no listing or search |
| `decided_at_utc`, `tz_offset` | when |

One thing is filed under one label at most once. A new index on
`target` answers "which labels is this filed under", what a contact's
page and a chip's menu show. A filing names a contact by the id it had;
a contact merged since is read as the one it was merged into
(`ContactsReader::contact`), as a link of *Home* already is.

The new columns are a new shape of the store, so it gets a rung on its
ladder (`AGENTS.md` § "Keep a forward path for existing data"); every
existing entry is a folder or a link, by whether it has a target.

## Saying no

A label holds what is filed under it; it cannot say that something is
*not* under it. Today a contacts label can be out (`applies` false), for
two reasons:

1. **`real`.** "This sender is a person, not spam" is a flag on a
   handle, not a label a person files things under. It stays in the
   contacts store, where *Unfiled*'s *Hide this sender* sets it.
2. **A suggestion a person turned down.** That is a filing marked
   `turned_down` (§"What is stored").

## Searching by label

The search already has `label:`, which `in:` also spells (Gmail's
`in:sent`). It finds a source's own labels by name: an email's labels and
mailboxes, a photo's keywords and albums (`docs/user/searching.md`).
Those are filings too: a source files a thread under each of its labels
(`filings`).

The proposal is **one key**: `label:Work` and `in:Work` find what a
source filed under a label called Work and what a person filed under a
label of *Home* called Work, together, matched by name as `label:`
matches today. A person types one word for one idea, whoever made the
label. What a filing finds is the rows of what it names: a document's
row, everything under a place (the Library plan's step 7 range), every
row with a contact or a handle.

## Where labels show

- **The Library tree** draws a label where the person put it, with a
  label's mark rather than a folder's, and its filings under it, each as
  the chip of what it names.
- **A thing's labels**: a chip's menu and a contact's page list the
  labels it is filed under, each a chip, and *Add a label…* files it
  under one.
- **The contacts app** shows a contact's labels as now, read from the
  filings that name the contact or one of its handles; adding a label
  there files the contact. *Applets › Contacts* stops listing labels.

## Moving the labels people have

Every label a person or an agent gave a contact today moves once into
*Home*:

1. Each label (but `real`) becomes a label of *Home*, its name the
   label's text, in a folder of *Home* the move makes, *Contact labels*,
   which the person may then rename, empty or remove.
2. Each row that says the label is in becomes a filing under it, of the
   subject: `datalib:contact/<id>`, or the handle's name. It carries who
   made it and why.
3. Each turned-down suggestion becomes a turned-down filing.
4. The contacts store stops keeping labels, but `real`.

## The TNG duplicate

The TNG library shows "Senior staff" twice: the label Picard gave seven
contacts, under *Applets › Contacts*, and the `tng_contacts` source's own
contact group "Senior Staff", under that source. After the move, the
first is a label in *Home › Contact labels* and the second stays the
source's. They are different things, one upstream's and one the
person's, each in its own place in the tree, as a Gmail label and a
label a person made can share a name. `label:"Senior staff"` finds both.

## Order of work

Each is one PR, useful alone.

1. **Names for a contact and a handle.** Done (#2161):
   `datalib_uri::Name` reads and writes `datalib:contact/<id>`, and a
   handle as its chip links to it (`mailto:`, `tel:`, … else
   `datalib:handle/<kind>/<value>`), and a link of *Home* can name
   either.
2. **Labels and filings in *Home*'s store.** The `kind` column and the
   filing columns, the index on `target`, the rung; the grid applet's
   routes make a label and file a thing under one, and the tree draws
   them. A person can label anything from then on.
3. **A thing's labels**: the route that lists them by `target`, and the
   chip menu's *Add a label…*.
4. **`in:<folder>` as a scope**: the Library plan's step 7, the path
   column and the union of ranges.
5. **`label:` and `in:` find labels of *Home* too**, by name.
6. **The contacts app reads and writes labels as filings**, and the
   tree stops listing contact labels under *Applets*.
7. **The move** of the labels people have, then the contacts store drops
   its `labels` table but `real`.

## Questions

1. **Does a label inside a label include what is filed under the inner
   one?** In Gmail it does not: "Work" shows only what carries "Work".
   Recommended: the same. `label:Work` finds Work's own filings; the
   Library plan's "under" scope covers the inner labels too, as it would
   any folder.
2. **One search key or two** (§"Searching by label")? Recommended: one.
3. **Who writes a filing an agent suggests?** The contacts applet takes
   an agent's proposals today, but *Home*'s one writer is the grid
   applet, and no applet can call another. Either agents call the grid
   applet's routes themselves, or the contacts applet keeps taking
   proposals and the UI moves them over when a person reviews them.
   Recommended: agents call the grid applet, one way for every label.
4. **Who runs the move**, which reads one curated store (contacts) and
   writes another (*Home*), each with its own writer? Recommended: the
   grid applet, *Home*'s writer, reading the contacts store as it already
   does for the tree, once, when it first opens *Home* at the new shape;
   the contacts applet drops the table at its next rung.
5. **Where the move puts the labels.** Recommended: one folder, *Contact
   labels*, so a person with many does not find *Home*'s top full of
   them, and can move each where they like.
