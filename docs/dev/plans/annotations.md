# The Annotations applet: what a person says about anything

*Proposal (2026-12-01). Step 1 is built (#2161). Steps 2, 4, 6 and 7
are built on the branch `claude/dazzling-fermi-gmiyut`, with step 3's
chip menu, and steps 5 and 8 are not; where the build differs from what
follows, this is what was built
([`annotations/README.md`](../../../datalib/backend/annotations/README.md)
is the reference):*

- *Search reads what a person said when it runs, as terms of the shape
  the index keeps for a source's labels and ratings, matched by the same
  rules; a source's own stay in the index, and the grid applet's
  `POST /said_by_sources` reads them for the Annotations card. Nothing is
  copied either way.*
- *The tree lists the labels directly under *Applets › Annotations*,
  with no *Labels* node between, each drawn with ✊.*
- *A chip's menu has one entry, *Annotate…*, which opens the
  Annotations card on the thing: its labels, stars, thumbs, comments
  and what its source said. A drop onto a link of a label in *Home*
  does not file yet.*
- *`comment:` finds a comment's words; free text does not. A reply is a
  comment on an annotation's name; the card does not draw replies yet.*
- *The first open also makes the label *Bookmarks*, an ordinary label.*
- *A filing names its label by uuid, role or name; an annotation keeps
  the name its target had (`shown_as`).*

*It follows the Library tree plan ([`library_tree.md`](library_tree.md)),
and replaces the labels plan of 2026-11-30, which put labels in
*Home*, and where the contacts app keeps labels and `real`.*

## The problem

1. **Only a contact or a handle can carry a label a person gives.** The
   contacts store keeps labels in its own `labels` table
   (`contacts/src/schema.rs`), keyed by the subject and the label's text.
   There is no way to label a document, a channel or a source.
2. **A label is its text.** The store keeps no id for one, so a label
   cannot be renamed: taking it off and putting it back under another
   spelling makes another label.
3. **A label lives inside one applet.** The Library tree lists contact
   labels under *Applets › Contacts* by reading the contacts store
   (`library.rs::label_counts`).
4. **Nothing else a person says about a thing has a place.** Sources
   bring their own: a Lightroom photo's stars, its pick or reject flag
   and its nested keywords (`NormalizedPhoto::rating`, `pick`,
   `keywords`), a Gmail thread's labels. A person cannot give a message,
   a document or a channel stars, a thumbs up or down, or a comment of
   their own.

## The idea

**An annotation is something a person says about a thing, that names
the thing and is not part of it.** An agent may say one too, which
waits for a person, as an agent's contact label does today. A new
applet, *Annotations* (`datalib_annotations`), keeps them in its store
under `datalib_curated/datalib_annotations/` and is its one writer, as
the contacts applet is of the contacts store.

Four kinds to start with:

1. **A filing**: the thing is under a label.
2. **A rating**: one to five stars, as a Lightroom photo has.
3. **A pick**: thumbs up or down, as Lightroom's pick and reject flags.
4. **A comment**: text. A reply is a comment on a comment.

What follows from that:

1. **Anything with a name can be annotated**: a contact
   (`datalib:contact/<uuid>`), a handle (`mailto:…`), a document, a
   place, a source, a step, a label, an annotation. Those names are
   what step 1 built.
2. **Every annotation is a data node with its own name**,
   `datalib:annotation/<uuid>`, so it can be linked to from *Home*,
   pinned, commented on and opened, as anything else in the library.
   It lives in the Annotations app. The tree lists places, so it shows
   no row per annotation, as it shows none per contact.
3. **A label is a place in the Annotations app**: *Applets ›
   Annotations › Labels*, and the labels a person nests inside one
   another under that. It keeps the name a contact label has today,
   `datalib:node/<uuid>`, and its uuid never changes, so renaming it or
   moving it keeps every link, pin, filing and search that names it.
4. **An annotation never moves what it is about.** One thing carries
   many labels, so no label is its parent. Show in canonical location on
   a filed contact opens *Applets › Contacts*, never the label.
5. ***Home* stays folders and links.** A label a person wants in *Home*
   is a link to it, as a symlink is: drawn as a folder, with what is
   filed under it inside, and dropping a thing onto it files the thing.
6. **A source's own annotations stay the source's.** A Gmail label or a
   Lightroom rating is upstream's. The search finds a source's and a
   person's under one key (§"Searching").

## Contacts and annotations

The line between the two apps:

- **The contacts app keeps what a contact is made of**: its name, note,
  fields and photo, the handles linked to it, its merges, and the links
  a person turned down (`not_linked`). It also keeps `me`, which
  contacts are the person whose library it is: that means something
  only of a contact, and `from:me` reads it there.
- **Everything said about a contact or a handle that is not part of it
  is an annotation**, in the Annotations app.

By that line:

1. **A contact's labels are filings.**
2. **`real` is an annotation.** Today it is a row of the contacts
   store's `labels` table named `real`: in when a sender is a person or
   a machine the person wants, out when it is spam, no row when nobody
   has said. It becomes a label the Annotations app makes itself, with
   the role `real`. A role is how JMAP marks its special mailboxes
   (`inbox`, `junk`): the app finds the label by its role, never by its
   name, so a person may rename it. *Unfiled*'s *Hide this sender* files
   the handle out of it (§"Saying no"), and *Unfiled* reads it to hide
   the sender.

What changes for the contacts app:

- A contact's page shows the annotations on the contact and its
  handles, read from the Annotations app, and adding one there calls the
  Annotations app's route. The UI makes both calls; no applet calls
  another.
- A merge no longer moves labels: an annotation on a merged-away
  contact is read as the survivor's (`ContactsReader::contact`), and
  where both have one of a kind that is one per thing (a rating), the
  survivor's own wins, as a merge decides today.
- An agent's proposal to the contacts app's `/review` stops carrying
  `labels`; the agent sends them to the Annotations app. A proposal
  that still carries them is refused with a message naming the new
  route, so an agent written for today's contract
  (`docs/user/contacts_app.md`) learns where they went.

## Labels

**At least as much as IMAP and JMAP can say.** What they and Lightroom
have:

| | nested | one thing in many | special ones | sibling names |
| --- | --- | --- | --- | --- |
| IMAP | yes, by a delimiter in the name | a copy per mailbox (Gmail shows each label as one) | `\Junk`, `\Sent` (RFC 6154) | unique |
| JMAP | yes, `parentId` | yes, `mailboxIds` | `role` | unique |
| Lightroom keywords | yes | yes | no | unique |

So a label:

1. has a uuid and a name, the name unique among its siblings, ignoring
   case, as a contact label's text is today
   (`review::spelled_as_held`);
2. has a parent, another label, or none for one at the top of *Labels*;
3. may have a role, at most one label per role;
4. holds any number of things, and a thing may be under any number of
   labels, once each.

A label inside a label is a kind of it ("Clients" inside "Work"), as a
Lightroom keyword inside another is: `label:Work` finds what is filed
under Clients too (Question 1). A person who wants labels arranged side
by side without that meaning puts links to them in a folder of *Home*.

## Saying no

A filing is in, out, or not there, as a contact label is today
(`labels.rs`):

- **In**: the thing is under the label.
- **Out**: a person said it is not. That is what *Hide this sender*
  writes for `real`, and what *No* on an agent's suggestion writes, so
  the agent does not suggest it again. An out filing is in no listing
  under the label and is not found by `label:`.
- **Not there**: nobody has said, which is most things.

A rating and a pick have no out: a person takes their own back by
removing it. An agent's rating or pick a person said *No* to is kept
with no value, for the same reason as a filing's out.

## What is stored

Two tables in the Annotations store:

| `labels` column | what it says |
| --- | --- |
| `label_uuid` | the label's id, the uuid of its `datalib:node/` name |
| `name` | as typed, trimmed (`labels::normalize_label`) |
| `parent_uuid` | the label it is in, or null |
| `role` | `real`, … or null |
| `created_at_utc`, `tz_offset` | when |

| `annotations` column | what it says |
| --- | --- |
| `annotation_uuid` | its id, the uuid of its `datalib:annotation/` name |
| `kind` | `filing`, `rating`, `pick` or `comment` (`AnnotationKind`) |
| `target` | the name of what it is about |
| `label_uuid` | a filing's label |
| `value` | a filing's in (1) or out (0); a rating's stars; a pick's 1 or -1; null on an agent's rating or pick a person said *No* to |
| `text` | a comment's text |
| `decided_how`, `agent`, `reason`, `confidence`, `run` | who said it, and an agent's why, as a contact label row has them |
| `reviewed_at_utc` | a person has had their say on an agent's annotation; one without waits as a suggestion |
| `decided_at_utc`, `edited_at_utc`, `tz_offset` | when |

One table of annotations, not one per kind, so "everything said about
this" is one query and the review of an agent's suggestions is one
flow (Question 2). An index on `target` answers that query; one on
`label_uuid` lists a label. One filing per thing per label, one rating
and one pick per thing; comments as many as are written.

A target is named as `datalib_uri::Name` writes it. A contact merged
since is read as the one it was merged into. A target that is gone (a
contact deleted, a document gone upstream) keeps its annotations,
drawn with the target gone, as a link of *Home* is, and a person may
remove them (Question 4).

The store is new, so its ladder starts at its first shape; it gets a
`StoreKind` and a row in `docs/dev/app_stores.md`.

## Searching

- **`label:Work` and `in:Work` find what a source filed under a label
  called Work and what a person filed under one**, together, matched by
  name as `label:` matches today. A person types one word for one idea,
  whoever made the label.
- **`rating:` finds a person's stars too**, with the comparisons it
  takes today (`rating:>=4`). A pick gets a key of its own (Question 3).
- **What an annotation finds is the rows of what it names**: a
  document's row, everything under a place (the Library plan's step 7
  range), every row with a contact or one of its handles.
- **No document renders again** when a person annotates something. The
  grid applet reads the Annotations store at the time of the search, as
  it reads the contacts store for `from:contact:`.

## Where annotations show

- **The Library tree**: *Applets › Annotations*, its labels under
  *Labels*, nested as the person nested them. Picking a label lists its
  filings beside the tree, each as the chip of what it names. Picking
  *Annotations* lists the agents' suggestions waiting, then the newest
  annotations. *Applets › Contacts* stops listing labels.
- ***Home***: a link to a label, drawn as a folder.
- **A chip's menu**: the thing's labels, its stars and pick, and how
  many comments it has, with *Add a label…*, *Rate*, *Comment*.
- **A contact's page** and **the contacts app** show a contact's
  labels as now, read from the Annotations app.

## How the pieces talk

- **The UI writes through the Annotations applet's routes.** No applet
  calls another.
- **The grid applet reads the Annotations store**, read-only, to draw
  the tree and answer a search, as it reads the contacts store; decided
  2026-11-30 that this is fine while we own both.
- **The Annotations applet reads the contacts store**, read-only, to
  follow a merge.
- **An agent calls the Annotations applet** with its suggestions, under
  the rules a contact label has today (`labels.rs`): an agent writes
  over nothing, or over its own that no person has reviewed; a person's
  word stands. Its contract is a new page, `docs/user/annotations_app.md`,
  compiled into `datalib-step help` as `contacts_app.md` is.

## Moving what people have

1. **The applet reaches every root that has the contacts app.** The
   starter config lists it, and `datalib-http`'s config upgrade adds it
   to a config whose contacts applet is on, without asking.
2. **The Annotations applet copies the contact labels once**, when it
   first makes its store: it reads the contacts store's `labels` table
   at one commit, read-only, and writes
   - each label but `real` as a label at the top of *Labels*, its uuid
     the one the tree gives it now (`datalib_contacts::label_node_uuid`),
     so every link, pin and layout naming it keeps working;
   - each row as a filing of `datalib:contact/<id>` or of the handle's
     name, in or out, with who said it and why;
   - `real`'s rows as filings under the label with the role `real`;
   - the contacts commit it copied, in a row of its own.
3. **The contacts app stops reading and writing its `labels` table** in
   that release, and drops it at a later rung, once it reads that row
   in the Annotations store. Whichever applet starts first, nothing is
   lost.

The TNG library keeps two "Senior staff"s after the move: the label
Picard gave seven contacts, now under *Applets › Annotations ›
Labels*, and the `tng_contacts` source's own group "Senior Staff",
under that source. They are different things, one the person's and
one upstream's; `label:"Senior staff"` finds both. The TNG library
gets an Annotations store of its own fixture, and the curated overlay
checks it as it checks the contacts store.

## Order of work

Each is one PR, useful alone.

1. **Names for a contact and a handle.** Done (#2161).
2. **The Annotations applet, with labels and filings, and the move.**
   The store, the routes (make, rename, move and remove a label; file
   and unfile a thing; list what is said about a thing; an agent's
   suggestions and their review), the tree under *Applets ›
   Annotations*, the config upgrade, the copy of the contact labels and
   `real`, and the contacts app and *Unfiled* reading them from there.
   The largest step: the contact labels cannot stay in two places.
3. **Labels on anything**: a chip's menu lists a thing's labels and
   *Add a label…*; a link of *Home* to a label is drawn as a folder,
   and a drop onto it files.
4. **`label:` and `in:` find a person's labels too.**
5. **`in:<folder>` as a scope**: the Library plan's step 7, the path
   column and the union of ranges.
6. **Ratings and picks**: the kinds, the chip menu, `rating:` and the
   pick's key.
7. **Comments**: the kind, replies, the chip menu, and a comment's
   words finding what it is on.
8. **The contacts store drops its `labels` table**, a release after
   step 2.

## Questions

1. **Does a label inside a label include what is filed under the inner
   one?** Gmail's and JMAP's do not: "Work" shows only what carries
   "Work". Lightroom's keywords do, and so does `label:` on a photo's
   keywords today ("and the keywords above them",
   `docs/user/searching.md`). Recommended: they do, as our search
   already does and as a folder's scope will; side-by-side grouping is
   what a folder of *Home* is for.
2. **One table of annotations, or one per kind?** Recommended: one
   (§"What is stored").
3. **What is a pick's search key?** Lightroom calls it a pick; a person
   says thumbs up. Recommended: `pick:up` and `pick:down`, and `pick:`
   finds a Lightroom photo's flag too, as `rating:` finds its stars.
4. **What happens to an annotation whose target is gone?**
   Recommended: it stays, drawn with its target gone, and the
   Annotations pane lists such ones so a person can remove them; an
   annotation is the person's, and nothing upstream does should delete
   it.
