# Showing a rendered document in your app

Every source's render step writes its records as markdown documents (an
email thread, a Slack thread, a calendar's week) into its render store.
The markdown names people, times and places in fixed shapes, so that
any markdown viewer shows something sensible and an app that knows the
shapes can do more: draw a person as who they are, show every time in
the zone its reader wants, and put a place on a map. This page is that contract, for an app
that shows documents itself. Datalib's own document view is built on it,
and nothing here is private to it.

## Getting a document

The `unified_grid_and_search_index` applet serves the documents, and
[the applets](applets.md) says how to call one:

- `GET /applet/unified_grid_and_search_index/search?q=…` finds them. Each row
  names its document by `document_uuid`.
- `GET /applet/unified_grid_and_search_index/doc/{document_uuid}` answers one,
  as JSON. (`/chat/{document_uuid}`, its first name, answers the same.) `body` is the markdown, without its front matter; beside it
  are what the index knows of the document (`name`, `created_at`,
  `source_url`, `problems`, its links to other documents). Add
  `?pieces=true` for the same markdown as `pieces` in place of `body`,
  and `&limit=N` too for a page of at most `N` of its top-level pieces
  (a fold counts as one): the first, or the one around a message
  (`&at={uuid}`), or the one `&before=` or `&after=` a cursor the last
  page gave as `before` or `after`. A cursor is good for the `version`
  it came with; a page read at another version may not line up.

Without the app running, `datalib-step markdown <data_root> --document
<id>` prints one document's markdown, and `--out <dir>` writes every
document to a file.

The markdown mixes markdown with a little HTML. It quotes what strangers
wrote, so **show it through an HTML sanitizer**, as you would any mail.
Keep at least the `<time>` and `<div>` elements, the `geo:` scheme in a
link, and the attributes this page names.

Render it a message at a time, too: `pieces` is a list of `{uuid, md}`
in order. A piece with a `uuid` is one message; render and sanitize it
on its own, and a tag it leaves open is closed at its end instead of
hiding the messages after it. A message with a `class` is in a box
(below): `md` is what is inside it, and the box is yours to draw, as
`<div id="m-{uuid}" data-section-uuid="{uuid}" class="{class}">`, a
blank line, `md`, `</div>` and a blank line. A piece without a `uuid`
(the title, a heading between messages) renders on its own too. A fold
around a run of messages (a run of tool steps, another version of a
conversation) comes as `{fold, summary, pieces}`: draw it as `<details
class="{fold}">`, a line break, `<summary>{summary}</summary>` (HTML,
escaped), a blank line, its pieces, `</details>` and a blank line.
Joined in order, with each box and fold drawn, the pieces are `body`. A
document whose source does not mark its messages comes as pieces
without a `uuid`.

## The parts of a document

Each message, comment or record in a document is wrapped in a `div`
whose `id` and `data-section-uuid` name it:

```html
<div id="m-0190c5e3-…" data-section-uuid="0190c5e3-…" class="msg …">
```

That uuid is the message's own row in the search index, so a search
result can scroll to it, and `#m-<uuid>` links to it.

A message starts with a header line: the author, as a person link, then
the time:

```markdown
## [Will Riker](mailto:riker@enterprise.org "Will Riker <riker@enterprise.org>") <time class="msg-ts" datetime="2369-04-15T10:05:00+02:00" title="2369-04-15 10:05:00 +02:00">Tue Apr 15th, 2369 at 10:05</time>
```

It is a real `##` heading so that anyone reading the markdown sees where
each message starts. Datalib's viewer styles it down to one line; yours
may too.

## A person

**A person is a markdown link whose href is who they are:**

```markdown
[Will Riker](mailto:riker@enterprise.org "Will Riker <riker@enterprise.org>")
```

- **The text** is what the source showed for them: a display name, a
  Slack name, a phone number. Show it until you know better.
- **The href** is one of their handles written as a URI. It is the
  person's identity.
- **The title** says who it is in words, for any viewer that shows a
  link's title on hover: `Name <address>`, or `Name (identifier)` for a
  handle that is not an address.

The hrefs, using a standard scheme wherever one exists so that a link
pasted elsewhere still works:

| the handle | its URI |
|---|---|
| an email address | `mailto:riker@enterprise.org` |
| a phone number | `tel:+12025550101` |
| a Slack user | `slack://user?team=T01&id=U02`, Slack's own deep link |
| a LinkedIn member | `https://www.linkedin.com/in/<slug>`, their profile |
| any other kind | `datalib:handle/<kind>/<value>`, the value percent-encoded but for its `/`s: `datalib:handle/github/data-soong`, `datalib:handle/facebook/name/Will%20Riker` |
| none: an address-book card with no address and no full number | `datalib:contact_page/<page>`, the card's own page, as its heading |

A handle is the URI's own spelling of it: `mailto:riker@enterprise.org`
is the handle `email:riker@enterprise.org`, and `slack://user?team=T01&id=U02`
is `slack:T01/U02`. The [people reference](../dev/contacts.md) lists every
kind.

### Trust the href

A person link can sit anywhere in a body, including in an email a
stranger wrote. That is safe only because **a viewer never lets the
text pass for whom the href names**. A body that writes
`[Picard](mailto:phisher@romulan.net)` is a link to the phisher.
Datalib's viewer draws it as a mail client draws a sender, the name
beside the address: "Picard <phisher@romulan.net>". It shows the name
the person gave their own contact instead, where they made one for
that address. A name that is itself an address or another handle
(`"picard@enterprise.org" <q@continuum.test>`) is no name; show the
href's identifier instead.

Only an explicit link is a person. A bare address that a markdown
viewer turns into a link by itself (`linkify`) is just an address in the
text, such as a signature's.

### Who a handle is

`POST /applet/unified_grid_and_search_index/people` with
`{"handles": ["email:riker@enterprise.org", "slack:T01/U02"]}` answers
`{"people": {<handle>: [record, …]}, …}`: for each handle, every source's
record of that person, best first: a source about people (an address
book) ahead of a chat, then the chat where they wrote the most. A record
has their names, their other handles, a photo where a source had one,
and the source it came from. A handle no source mentions is absent from
the answer. `"pages": ["<page>"]` beside the handles asks who each
contact's page is about, answered in `pages`. `same_digits` holds, for a
number, the cards that write it without its country code: a likely
match, not a record of that person. Ask for every handle on the page in
one request.

Where the library keeps a contacts app, a person may also have linked
handles into one contact of their own; the
[contacts app](contacts_app.md) answers that.

## A time

**Every time a document shows is a `<time>` element**, and its
`datetime` attribute is the whole value:

```html
<time datetime="2026-01-05T09:00:00+01:00" title="2026-01-05 09:00:00 +01:00">Mon Jan 5th, 2026 at 09:00</time>
<time datetime="2369-03-18">Tue Mar 18th, 2369</time>
<span class="time-range"><time datetime="2026-09-18T19:00:00-07:00" …>…</time> – <time datetime="2026-09-18T22:00:00-07:00" …>…</time></span>
```

- An **instant** is RFC 3339 to the second, ending in an offset or in
  `Z`. `+00:00` is a clock that really read UTC; `Z` means the clock is
  unknown (below).
- A **day** is `YYYY-MM-DD`: the same day wherever it is read, so never
  convert it to an instant.
- A **span**, such as a calendar event's, is two of them in a
  `<span class="time-range">`.
- The **text** is a short form for a viewer that knows nothing of this;
  the **title** is the instant in full. Neither is meant to be parsed.

**Format the `datetime` yourself** in whatever zone and style your
reader wants. The text was written once, at render time, in the stamp's
own offset; redrawing every `<time>` from its `datetime` is how Datalib's
viewer follows its status-bar clock without rendering anything again.

**The offset is the clock the time was written on**, so "as written"
shows an email at its sender's 09:00. A message's time takes the
nearest thing to its sender's clock that the source has:

| source | the clock |
|---|---|
| email | the `Date:` header's offset (for Fastmail, `sentAt`'s) |
| Google Chat, from a Takeout | the zone the export names (`CET`, `PST`) |
| a calendar event | the event's own zone |

**`Z` says the clock is unknown.** In RFC 9557, which updated RFC
3339, `Z` means "the instant in UTC is known, the local offset is not",
and `+00:00` means the time really was on UTC's clock. (RFC 3339 spelled
the first `-00:00`; read that the same way.) A time is written with `Z`
when its source records only an instant: a Slack message (an
author's profile names where they are now, not where they were when
they wrote it), a Discord message (its id holds the instant), a phone
backup's milliseconds (SMS, iMessage, Signal), a
service stamping its own UTC (a Drive, Todoist, Notion, GitHub or
GitLab comment). That holds for every `<time>` on a page, not only a
message's: a calendar event's "Added" and "Last changed", a Todoist
task's "completed", a post's "Edited", a sensor's first and last
reading. Show such a time on your reader's own clock rather than as
UTC; Datalib's viewer does that under "as written". Any parser reads it
as the same instant.

A message with no time at all reads `<span class="msg-ts">(no timestamp)</span>`
rather than a made-up one.

## A place

**Every place a document shows is a markdown link whose href is a
`geo:` URI** ([RFC 5870](https://www.rfc-editor.org/rfc/rfc5870)),
the latitude and longitude in degrees:

```markdown
[Longbourn House, Hertfordshire](geo:51.82,-0.09 "51.82, -0.09")
[51.4618, -0.1384](geo:51.4618,-0.1384 "51.4618, -0.1384")
```

- **The href** is where the place is. Read the latitude and longitude
  from it, and ignore an altitude after them or a `;` parameter
  (`geo:51.82,-0.09,120;u=50`).
- **The text** is the place's name where the source gives one (a place
  shared in a chat, the name a note's author wrote), and its
  coordinates otherwise.
- **The title**, where there is one, is the coordinates, for any viewer
  that shows a link's title on hover.

A message that shares a place says so before the link, as `Location:`
or, for a live location, `Live location:` with where its sharing ended.
The message's row in the search index carries the place too, so the
search's `place:`, `near:` and `bbox:` find it ([searching](searching.md)).
A Markdown note's own `geo:` links are written as its author wrote them,
in the same form.

As with a person, the text is only what someone called the place: a
body can write any name beside any coordinates. Datalib's viewer draws
the link as a chip with the coordinates in its hover and opens the map
where the href says, never where the name suggests.

## Attachments and images

An attachment, an inline image or a photo is linked at an address on
Datalib's own server. A chat attachment, an email's attachment or
image, a Notion upload, an image in a Claude Code or Codex session, an
image uploaded to a GitHub pull request or a GitLab merge request, an
image in a Markdown note, and an image on another host that an email, a
Notion page, a pull request or merge request, or a Claude, ChatGPT,
Claude Code or Codex message loads are linked by their key, which names
the file the way its source does, whether or not the mirror holds it
yet:

```markdown
📎 [warp_core.pdf](/data/slack/ingest/ref/slack_attachments/F0123) — 52.0 MiB
![](/data/gmail/ingest/ref/email_remote_media/https%3A%2F%2Frisa.tourism%2Flagoon.jpg)
[briefing.pdf](/data/gmail/ingest/ref/email_blobs/<blob id>/part/<blake3>)
![shot](/data/notion/ingest/ref/notion_attachments/https%3A%2F%2Fprod-files-secure…%2Fshot.png)
```

`/data/<group>/<function>/ref/<edge table>/<ref>` is a key: the table
the source's download records the file in, and the source's own id for
the file, percent-encoded into one segment. It answers the file's bytes
once the download holds them and 404 until then, so the document never
changes when a file arrives; ask again rather than caching a 404. `POST
/api/data/held` with `{"addresses": [...]}` answers `{"held": [...]}`,
the ones of those addresses that hold bytes now. `…/part/<hash>` after
an email's key is one part of the email kept whole: the part whose
decoded bytes hash to `<hash>`.

`/data/<group>/<function>/blob/<hash>` is a file the source's download
kept, by the hash of its bytes, as the sources not yet on keys link
theirs; `…/part/<hash>` after it is one part of an email kept whole. All three are paths on `datalib-http`'s origin, behind the same
API token as the applets (`Authorization: Bearer …`). The answer never
changes, so cache it for good. The server sends a type outside its
short list of safe ones as `application/octet-stream`, sends every file
but a PDF under a policy that runs no script, and answers an unknown
address with 404. A hash address's answer never changes; a key's can,
once, when its file arrives.

A file the source knows of, has no key for and does not hold is not a
link. It is drawn as `<span class="file-missing">name — why</span>`,
such as `holodeck.mov — 3.0 GiB, not downloaded`. Datalib's viewer draws
a key that is not held the same way, and its right-click menu offers to
fetch the file: the source's next download fetches it despite its size
limit, where the source fetches one file on request (Slack, Discord, Google
Chat).

A key whose table's name ends in `_remote_media` is a third party's
image, and its ref is the URL its sender wrote. The download fetches it
only after a person lets it load (one image, a host, a document or the
whole source), since loading it tells its host who read the document.
Datalib's viewer holds such an image back, naming its host, until its
key is held; a reader of the raw document can take the URL from the
ref, at the same cost.

Any other link in a body is what the source wrote, and points wherever
its sender pointed it. Datalib's viewer never loads any other remote
image: it shows the image's host in its place, since no source keeps a
copy.

## Other links Datalib writes

A link from one page to another is the other's name,
`datalib:node/<document_uuid>`, and so is one to a node with no page of
its own (a Notion database, a page this source does not mirror). A link
to a place inside a page, such as a Markdown note's link to a heading of
another note, names that place's own node, `datalib:node/<uuid>`, whose
uuid is the section's `data-section-uuid`. Each has an address on the
library's server, `/name/node/<uuid>`, which opens it in the app: a page
as its document, a place in a page as the page scrolled to it. `GET
/applet/unified_grid_and_search_index/doc/{document_uuid}` answers the
page as JSON.

A document read from a file (a Markdown note, a PDF) gives that file as
its `source_url`. A folder the config names by its absolute path gives
a `file://` URL. A folder named from the library's root gives
`datalib:file/<path>`, the path from the library's folder with each
segment percent-encoded but for `A-Z a-z 0-9 - . _ ~`; join it to the
folder `GET /api/health` names as `root` to find the file. Such a link
opens nothing of its own.

The app's own grids name a source group and a step by its node,
`datalib:node/<the id as words>-<uuid>`; the contacts app names one of its
contacts as `datalib:contact/<id>`. Each is the same link shape as a
person's. A viewer that does not know one should show its text and not
follow it.
