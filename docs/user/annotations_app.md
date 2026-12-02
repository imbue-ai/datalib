# The Annotations app

The Annotations app keeps what a person says about anything in their
library that has a name: a contact, a sender's address, a document, a
message, a photo, a channel, another annotation. There are four kinds of
annotation:

1. **A filing**: the thing is under a **label**. Labels are the person's
   own. They can be nested ("Clients" inside "Work"), and a thing can be
   under any number of them. A filing is *in*, or *out* when a person said
   the thing is not under it.
2. **A rating**: one to five stars.
3. **A pick**: thumbs up or thumbs down.
4. **A comment**: text. A reply is a comment on a comment.

Labels and filings are what the contacts app called labels; they moved
here, and the contacts app no longer has any (§"Moved from the contacts
app"). The app starts with two labels: *Bookmarks*, an ordinary label a
person may rename or remove, and the label with the role `real`
(§"`real`").

What a source says itself stays the source's: a Gmail label, an IMAP
mailbox, a Lightroom keyword, star rating or pick flag. Search finds a
person's and a source's under one key: `label:Work` finds what a person
filed under their label Work and what a source filed under a label called
Work ([Searching your mirror](searching.md)). The app draws a person's own
with ✊ beside them, so the two can be told apart.

Nothing can rebuild what the app holds from the sources, so every change
is a commit, and a person can see and undo each one. Nothing re-renders
or re-indexes when an annotation is made: search reads the app's store
when it runs.

This page is for an agent asked to do that work.

## Reaching it

It is the applet `datalib_annotations`, served at
`/applet/datalib_annotations/` on `datalib-http`, with the API token.
**It answers only while the app is up.**

```sh
TOKEN=$(cat <data_root>/system/api-token)
curl -H "Authorization: Bearer $TOKEN" "<origin>/applet/datalib_annotations/"
```

An answer of 502 naming `no applet "datalib_annotations"` means this
library's config has no entry for it. A library whose contacts app is on
gets one when the app next starts; the person can also turn it on in
**Add data source** → Annotations app.

`GET /applet/datalib_annotations/` lists every route, what each does and
its `kind`; so does `datalib-applet datalib_annotations --help`, with no
server. The kinds mean what they mean on the contacts app
([the contacts app](contacts_app.md#reaching-it)):

| `kind` | means | for an agent |
|---|---|---|
| `read` | changes nothing | yours to call |
| `propose` | recorded under your name, and waits for the person | yours to call: this is `POST /proposals` |
| `person` | recorded as the person's own word, final, never reviewed | **only when they asked for that very change** |

## Naming what an annotation is about

A `target` is any `datalib:` name ([links](../../datalib/backend/uri/README.md)):
`datalib:contact/<uuid>`, `datalib:doc/<uuid>` (a document) or
`datalib:doc/<uuid>#<uuid>` (a message in it), `datalib:photo/<uuid>`,
`datalib:node/<uuid>` (a place, such as a channel), `datalib:annotation/<uuid>`.
A handle is named by its link (`mailto:riker@enterprise.org`) or as
Datalib stores it (`email:riker@enterprise.org`); the app keeps the link.
Every chip's menu has *Copy link*, which gives a thing's name.

What is said of a contact merged into another is the survivor's: asking
about either answers the survivor's, and where both have a rating, the
survivor's own wins.

## 1. See what is already said

```sh
curl -H "Authorization: Bearer $TOKEN" "<origin>/applet/datalib_annotations/labels"
curl -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  "<origin>/applet/datalib_annotations/about" \
  -d '{"targets": ["email:offers@ferengi.test", "datalib:contact/4b1d0000-0000-4000-8000-000000000005"]}'
curl -H "Authorization: Bearer $TOKEN" "<origin>/applet/datalib_annotations/suggestions"
```

- `labels`: every label, with its `path` from the top, its `role` if it
  has one, and how many things are `filed` directly under it.
- `about`: everything said about each target, yours still waiting
  included (`awaiting: true`). `decided_how` of `manual` is the person's
  own word; `reviewed_at_utc` is when a person looked at an agent's.
- `suggestions`: what agents said that waits for the person.

## 2. Propose

Send one batch, and name yourself and the batch:

```sh
curl -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  "<origin>/applet/datalib_annotations/proposals" -d '{
    "agent": "claude",
    "run": "2026-11-mailbox",
    "annotations": [
      {"target": "email:riker@enterprise.org", "kind": "filing", "role": "real",
       "reason": "they wrote back", "confidence": 0.9},
      {"target": "email:offers@ferengi.test", "kind": "filing", "role": "real", "value": 0,
       "reason": "one-way offers", "confidence": 0.7},
      {"target": "datalib:contact/4b1d0000-0000-4000-8000-000000000005", "kind": "filing",
       "label": "Bridge crew"},
      {"target": "datalib:doc/7d000000-0000-4000-8000-000000000001", "kind": "rating", "value": 4}
    ]
  }'
```

- `kind` is `filing`, `rating`, `pick` or `comment`.
- A filing names its label by `label_uuid`, by `role`, or by `label`, a
  name: the one label called that, ignoring case, or the one at the top
  where several are, or a new label at the top when none is. Its `value`
  is `1` (in, the default) or `0`, for a close call you say is out.
- A rating's `value` is 1 to 5; a pick's is `1` (up) or `-1` (down); a
  comment has `text` and no value.
- `confidence` is 0 to 1, and the person reviews your least sure first.

The answer says what landed: `{"written": 3, "already": 1, "skipped":
[{"what", "why"}]}`. **Read `skipped`: the call still answers 200.** A
person's word stands, a No included, so an annotation they answered
another way is skipped; don't send it again under another name. You may
send a batch again over your own rows nobody has reviewed yet.

## 3. Hand it to the person

Nothing you sent counts until they say so: it is in no label's list, no
search finds it, and it shows only as a suggestion, with *Yes* and *No*,
on the contacts card's banner and the person's page. *Yes* makes it
theirs. *No* turns a filing around (in becomes out), keeps a rating or
pick with no value, so you are not asked again, and removes a comment.

## `real`

The label with the role `real` says whether a person or sender is spam:
in when they are someone the person deals with, or a machine they want
(a receipt, a notification); out when they are spam. The contacts
card's *Unfiled* tab hides a sender filed out of it, which is what *Hide
this sender* does. Find it by `role`, never by its name: the person may
rename it.

## Moved from the contacts app

Before this app, the contacts app kept labels on contacts and handles.
The Annotations app copied them, once, when it first opened its store:
each label at the top of its labels, keeping the id the Library tree gave
it, so every link and pin to it still works; `real` as the label with
that role. The contacts app's routes for labels are gone:

| was | is now |
|---|---|
| `GET /labels` | `GET /applet/datalib_annotations/labels` |
| `GET /contact/{id}/labels` | `POST /applet/datalib_annotations/about` |
| `POST /label` `{subjects, label, applies}` | `POST /applet/datalib_annotations/file` `{targets, label, in}` |
| `labels` in a contacts-app proposal | `POST /applet/datalib_annotations/proposals`; a contacts-app batch carrying `labels` is refused, saying so |
