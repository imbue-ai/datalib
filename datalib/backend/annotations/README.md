# The Annotations app's store

What a person says about anything in their library that has a name, and
the labels they make to say it with. The `datalib_annotations` applet
(`applets/src/datalib_annotations.rs`) is its one writer; the grid
applet reads it to draw the Library tree and answer a search, the
contacts applet to show a contact's labels. Its store is
`datalib_curated/datalib_annotations/annotations.doltlite_db`, and like
every curated store nothing can rebuild it: every write is a commit.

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
by its name, as JMAP marks its special mailboxes (`Role`). The one role
is `real`: a person or a sender filed in is not spam, filed out is; the
contacts card's *Unfiled* hides the senders filed out. The first open
also makes the label *Bookmarks*, an ordinary label a person may rename
or remove; the `once` table records that it was made, so it is never
made again.

## Who said so

The rules are the ones the contacts app kept for its links, for every
kind (`rules.rs`, pure functions over values):

- A person's word is final (`decided_how` `manual`). An agent's waits
  for a person (`reviewed_at_utc` none) and counts for nothing until Yes:
  no listing, count or search reads it.
- An agent writes over nothing, or over its own word no person has
  looked at; a person's word stands, a No included (`plan_agent`).
- A person saying what an agent said confirms it, and the row still
  names the agent; saying something else makes the row the person's
  (`person_says`).
- No to an agent's filing flips it; to a rating or a pick, keeps it with
  no value; to a comment, removes it (`on_no`).

## What came before

Labels were the contacts app's, in the contacts store's `labels` table,
keyed by a contact or a handle and the label's text. The first open of
this store copies that table at its head commit (`copy.rs`): each label
at the top, keeping the uuid the Library tree minted for it
(`contact_label_uuid`), so every link and pin to it still works; `real`
under the label with that role; and records the commit in `once`. The
contacts app no longer reads or writes the table, so whichever applet
starts first, nothing is lost. A contacts store the reader refuses (in
another shape) is not copied and not recorded, so the next open tries
again.

## How the search reads it

Search reads this store when it runs, so nothing is indexed again when a
person annotates something. `Said::terms` turns what a person said into
search terms of the shape the index keeps for a source's own labels and
ratings: what it is about, the kind, and the value a key matches (a
filing by its label's name and every label above it, a rating by its
stars, a pick by `up` or `down`, a comment by its text). The grid applet
matches them by the same rules as the index's terms
(`terms_keys::TermsValue::matches`) and gives each term the rows of what
matched (`query::SaidRows`), one more arm of the term's SQL
(`db.rs::said_clause`): for a node, the row itself, every row of it
when it is a document, and what is in it when it is a place; for a
contact or a handle, every row it took part in.

A source's own labels, keywords, stars and pick stay in the grid index,
where its render put them; the grid applet's `POST /said_by_sources`
reads them for the Annotations card, which draws them without the ✊ it
draws a person's with.
