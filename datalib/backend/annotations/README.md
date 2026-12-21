# The Annotations app's store

What a person says about anything in their library that has a name, and
the labels they make to say it with. The `datalib_annotations` applet
(`applets/src/datalib_annotations.rs`) is its one writer; the grid
applet reads it to draw the Library tree and answer a search, the
contacts applet to show a contact's labels. Its store is
`datalib_curated/datalib_annotations/annotations.doltlite_db`, a
curated store, which nothing can rebuild
([`app_stores.md`](../../../docs/dev/app_stores.md#the-curated-stores)).

What an agent is told about it is
[`docs/user/annotations_app.md`](../../../docs/user/annotations_app.md);
this page is how it works.

## What is said

An annotation names what it is about, its **target**: any `datalib:` name
(`datalib_uri::Name`), a handle by its link, or another annotation
(`datalib:annotation/<uuid>`, which is how a reply is a comment on a
comment). The store keeps a target in the one spelling `target_name`
writes, and the name the target had when the annotation was made
(`shown_as`), drawn for it once it is gone. Four kinds
(`AnnotationKind`):

| kind | `value` | a thing holds |
|---|---|---|
| `filing` | 1, in the label; 0, a person said it is not | one per label |
| `rating` | 1 to 5 stars | one |
| `pick` | 1, thumbs up; -1, down | one |
| `comment` | none; the `text` | any number |

A rating or a pick with no value is an agent's that a person said No to,
kept so the agent does not say it again.

## Labels

A label has a uuid (its Library tree node is `datalib:node/<uuid>`), a
name unique among its siblings whatever the case, and a parent label or
none. Renaming or moving one keeps its uuid, so every filing, link and
pin naming it follows. A label inside another is a kind of it: a search
for the outer one finds what is filed under the inner one
(`read::Said::terms`). A label with labels in it is not removed; move or
remove those first.

A **role** names a label the app makes and finds by what it is for, never
by its name, as JMAP marks its special mailboxes (`Role`). An open makes
the label of each role that has none, under its first free name. There
are two:

- `real`: a person or a sender filed in is not spam, filed out is; the
  contacts card's *Not in contacts* hides the senders filed out.
- `muted`: a problem filed in counts toward nothing (§"Muting a
  problem"). It is first called *Muted problems*.
- `bookmarks`: what a person keeps to come back to (§"Bookmarks"). It is
  first called *Bookmarks*.

## Bookmarks

A bookmark is a filing under the label with the role `bookmarks`, or
under a label a person made inside it. The app's ☆ in a pane's header
files what the pane shows there and ★ takes the filing away
(`datalib/ui/src/views/bookmarks.ts`); anything a filing may be about
may be bookmarked.

Releases up to 0.63 kept bookmarks apart, as folders and links in
`datalib_curated/datalib_home/home.doltlite_db`
([`home/README.md`](../home/README.md)), and made *Bookmarks* as an
ordinary label. Two things bring such a library forward:

1. Rung 4 of the ladder gives the top-level label called *Bookmarks*
   the role, if the store recorded making it. Where a person removed or
   renamed it, the open makes a new one, as for any role.
2. The first open copies the old store, once (`bookmarks.rs`, and the
   `once` table records it): a folder becomes a label inside *Bookmarks*
   with the folder's uuid, so a pin or a filing naming the folder names
   the label; a link becomes a filing of what it named under its
   folder's label, with the link's name as `shown_as`. Two folders in
   one place whose names differ only by case get a number, and a name
   longer than a label's is cut. The old file is left where it is and
   never read again.

## Muting a problem

A **problem** is a node saying what a step could not fully do to one
record, filed under what it is about (`etl/README.md` §"Problems stay in
the step that found them"). Many are true and cannot be fixed: a
corrupt PDF, a date written in a form nobody can parse, a file no source
reads. Counted for as long as they hold, they would keep the Dashboard's
"Needs you" from ever emptying, and hide among them a problem that does
need someone, such as an expired sign-in.

So a person can **mute** a problem they have seen: in a search's table
they select problems, right-click, and pick **Mute**. That files each in
the label with the role `muted`; **Unmute** takes the filing away.

- **The problem stays.** A search still finds it and the document's
  banner still lists it, both faded. `muted:no` leaves the muted ones
  out and `muted:yes` finds only them, whatever the label is called.
- **It counts toward nothing**: not its source, not the step that found
  it ([how a count is made](../etl/README.md#how-problems-are-counted)).
- **It lasts until the problem changes.** A filing names the problem's
  node, minted (`datalib_id::problem_node_id`) from what names the
  problem (the source, the record, the field, the reason) and never from
  its message or its stamps. A sync or a reset that finds the same
  problem again finds it muted; a problem that became another comes back
  unmuted.
- **An agent's waits for a person**, as anything an agent says does.
- **Only what is filed directly in the label is muted**, not what is in a
  label a person made inside it, so Unmute always undoes it.

Muting a whole kind (every "file no feed reads" from one source) and a
mute that expires are not built.

## Who said so

An agent proposes and a person decides, by the rules
[`contacts.md`](../../../docs/dev/contacts.md#agents-propose-a-person-decides)
gives for both apps; `rules.rs` holds them for annotations, as pure
functions over values (`plan_agent` decides what an agent may write).
What is particular to annotations:

- A person saying what an agent said confirms it, and the row still
  names the agent; saying something else makes the row the person's
  (`person_says`).
- No to an agent's filing flips it; to a rating or a pick, keeps it with
  no value; to a comment, removes it (`on_no`).

## How the search reads it

Search reads this store when it runs, so nothing is indexed again when a
person annotates something. `Said::terms` turns what a person said into
terms of the shape the index keeps for a source's own labels and ratings:
what it is about, the kind, and the value a key matches (a filing by its
label's name and every label above it, a rating by its stars, a pick by
`up` or `down`, a comment by its text). What each reaches, and how the
keys match, is
[`docs/user/searching.md`](../../../docs/user/searching.md).

A source's own labels, keywords, stars and pick stay in the grid index;
the search applet's `POST /said_by_sources` reads them.
