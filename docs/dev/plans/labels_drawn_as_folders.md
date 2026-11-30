# Labels drawn as folders: one way to put a label on anything

*Proposal (2026-11-30). Nothing here is built. It follows the Library
tree plan ([`library_tree.md`](library_tree.md)), whose folders and
links it reuses, and replaces where the contacts app keeps labels.*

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

**A label is a folder of *Home*, and applying it to something is putting
a link to that thing in the folder.** This is how a file system tags
things: a directory of symlinks, and one file linked from as many
directories as you like. It is also how Gmail shows labels, as folders a
message can be in several of. Datalib already has both halves: *Home*'s
folders and the links in them (`datalib/backend/home/README.md`).

What follows from that:

1. **A label has an id that is not its name.** A folder's uuid is minted
   once and never changes; its name is free text, editable. Renaming a
   label keeps every link, pin and search that names it, as a source's
   id is not its name (`AGENTS.md` § "A source's id is not its name").
2. **One thing carries many labels** by being linked from many folders.
3. **Anything with a `datalib:` name can be labelled**: a contact, a
   handle, a document, a place, a source, a step.
4. **"Everything with this label" is what the folder's links name.** It
   is the scope the Library plan's step 7 already computes for
   `in:<folder>`: the union of the canonical places its links resolve to
   (`library_tree.md`, step 7).
5. **No new store and no new kind of node.** The tree's rows stay three
   things: a node the pipeline makes, an entry of *Home*, a config entry.

## What a contacts label carries today, and where each part goes

A `labels` row has a subject (a handle such as `email:…`, or
`contact:<id>`), the label's text, and:

| field | what it says | where it goes |
|---|---|---|
| `applies` | the label is in, or out | in: a link. Out: see §"Saying no" |
| `decided_how` | a person or an agent | the link records who made it |
| `agent`, `reason`, `confidence`, `run` | an agent's suggestion and why | the link carries them |
| `reviewed_at_utc` | a person has had their say on an agent's row | the link carries it: a link an agent made waits for a person, as a suggestion does today |
| `decided_at_utc`, `tz_offset` | when | the link's stamp |

So a link of *Home* grows the fields a suggestion needs. That is a new
shape of the Home store, so it gets a rung on its ladder (`AGENTS.md`
§ "Keep a forward path for existing data").

## Saying no

A folder holds what is in it; it cannot say that something is *not* in
it. Today a label can be out (`applies` false), for two reasons:

1. **`real`.** "This sender is a person, not spam" is a flag on a
   handle, not a tag a person files things under. It stays in the
   contacts store, where *Unfiled*'s *Hide this sender* sets it.
2. **A suggestion a person turned down.** An agent proposed a label and
   the person said no; the row stays so the agent does not propose it
   again. With links, the turned-down link would stay too, marked
   rejected, so it is in no scope and the agent sees it was refused.

## Searching by label

The search already has `label:`, which `in:` also spells (Gmail's
`in:sent`). It finds a source's own labels by name: an email's labels and
mailboxes, a photo's keywords and albums (`docs/user/searching.md`).
Those are links too: a source files a thread under each of its labels
(`filings`), and the Library plan treats such filings and *Home*'s links
alike.

The proposal is **one key**: `label:Work` and `in:Work` find what a
source filed under a label called Work and what a *Home* folder called
Work links to, together, matched by name as `label:` matches today. A
person types one word for one idea, whoever made the label.

## Where labels show

- **The contacts app** shows a contact's labels as now, read from the
  folders that link to the contact or one of its handles; adding a label
  there adds a link.
- **The Library tree** shows them where they live, under *Home*.
  *Applets › Contacts* stops listing labels.
- **A document, a place, a source** shows its labels the same way, and
  takes one from its menu (*Add a label…*) or by a drag onto the folder.

## Moving the labels people have

Every label a person or an agent gave a contact today moves once into
*Home*:

1. Each label (but `real`) becomes a folder, its name the label's text.
2. Each row that says the label is in becomes a link in that folder to
   the subject, carrying who made it and why.
3. Each turned-down suggestion becomes a rejected link.
4. The contacts store stops keeping labels, but `real`.

## The TNG duplicate

The TNG library shows "Senior staff" twice: the label Picard gave seven
contacts, under *Applets › Contacts*, and the `tng_contacts` source's own
contact group "Senior Staff", under that source. Once labels are folders,
the first is a folder of *Home* and the second stays the source's. They
are different things, one upstream's and one the person's, each in its
own place in the tree, as a Gmail label and a folder a person made can
share a name.

## Order of work

Each is one PR, useful alone.

1. **Names for a contact and a handle.** Done: `datalib_uri::Name`
   reads and writes `datalib:contact/<id>`, and a handle as its chip
   links to it (`mailto:`, `tel:`, … else `datalib:handle/<kind>/<value>`),
   so a link of *Home* can name either.
2. **A link records who made it.** The Home store's `entries` gains who
   made a link, an agent's reason, confidence and run, whether a person
   has reviewed it, and whether it was turned down; a rung on its
   ladder.
3. **`in:<folder>` as a scope**: the Library plan's step 7, the path
   column and the union of ranges.
4. **`label:` and `in:` find *Home* folders too**, by name.
5. **The contacts app reads and writes labels as links**, and the tree
   stops listing contact labels under *Applets*.
6. **The move** of the labels people have, then the contacts store drops
   its `labels` table but `real`.

## Questions

1. **Is every folder of *Home* a label**, or only those in one folder
   (*Home › Labels*)? Recommended: every folder. A folder a person makes
   to arrange things and a label they apply are the same act here.
2. **One search key or two** (§"Searching by label")? Recommended: one.
3. **Who writes a label an agent suggests?** The contacts applet takes an
   agent's proposals today, but *Home*'s one writer is the grid applet,
   and no applet can call another. Either agents call the grid applet's
   `/library/link` themselves (with the new fields), or the contacts
   applet keeps taking proposals and the UI moves them over when a person
   reviews them. Recommended: agents call `/library/link`, one way for
   every label.
4. **Who runs the move**, which reads one curated store (contacts) and
   writes another (*Home*), each with its own writer? Recommended: the
   grid applet, *Home*'s writer, reading the contacts store as it already
   does for the tree, once, when it first opens *Home* at the new shape;
   the contacts applet drops the table at its next rung.
