# `datalib:` links

A `datalib:` link names something in a library: a page, a message in
it, a node of a source's tree, a photo, one of your contacts. It says *what* the thing is, never which screen
shows it, so it means the same pasted into a note, a chat or another app
as it does in Datalib. This crate, `datalib_uri`, writes and reads one in
the backend; [`ui/src/uri.ts`](../../ui/src/uri.ts) does the same in the
UI. Both are tested against the same cases,
[`ui/tests/uri-fixtures.json`](../../ui/tests/uri-fixtures.json), so a
case one side reads differently fails a test.

The design, and what is still proposed, is in
[`docs/dev/plans/datalib_uris.md`](../../../docs/dev/plans/datalib_uris.md).
The chips that draw a name in the app are in
[`docs/dev/chips.md`](../../../docs/dev/chips.md).

## The kinds

| Name | Names | Opens |
| --- | --- | --- |
| `datalib:node/<uuid>` | a node, by its uuid: a row of the grid index (a page, a message or a heading in one, a channel, a label, a folder); a folder or a link a person keeps under *Home* (`datalib/backend/home/README.md`); a label a person made in the Annotations app (`datalib/backend/annotations/README.md`); an area of the tree Datalib makes (`library::Area`); a source's data under *Data*, minted from the source's id (`library::source_data_uuid`); a `[[groups]]` or `[[steps]]` entry of the config, minted from its id (`library::group_uuid`, `library::step_uuid`) | a page: its document card. A row of a page: the page, scrolled to the row's section. A group: its source's card; a step: that card, at the step. Anything else: its node card, what is directly in it. One the index does not hold opens as the Library rooted there |
| `datalib:photo/<uuid>` | a photo or video, by its grid row's uuid | its document card, whose body is drawn by whichever applet says it serves `photo` (`docs/dev/applets.md`) |
| `datalib:applet/<id>` | an `[[applets]]` entry | its screen, where it has one |
| `datalib:contact/<uuid>` | one of your contacts, by its id in the contacts store; one merged into another reaches the one it was merged into | the person's card |
| `datalib:annotation/<uuid>` | something a person or an agent said about a thing, by its id in the Annotations store: a filing, stars, a pick, a comment. What a reply is about | nothing of its own yet: it lives in the Annotations app, and the tree lists none |
| `datalib:file/<path>` | a file in the library's folder, by its path from the library's root, each segment's bytes but `A-Z a-z 0-9 - . _ ~` written `%XX`: what a source that read files in the library gives as a row's `source_url` (`datalib_uri::file_link`) | nothing of its own: a document's ⋯ menu and the grid join the path to the library's folder, which `/api/health` names, and reveal the file there or copy its path |
| a handle's link: `mailto:`, `tel:`, `slack://user?…`, a LinkedIn profile's address, else `datalib:handle/<kind>/<value>` | a way to reach someone (`docs/dev/contacts.md`), as `datalib_handle::Handle::to_uri` writes it | the person's card |

The areas of the Library tree (*Data*, *Applets*, *Home*, *Manage*
and what *Manage* holds) are nodes like any other: `library::Area` mints
each one's uuid from its key by the one rule
(`docs/dev/entity_ids.md`), and the UI's copy,
`ui/src/generated/libraryAreas.ts`, is written from it (`bazel run
//datalib/backend/uri:library_areas.update`; a test fails when it
drifts).

Every id in a `node`, `photo` or `contact` name is a uuid
(`docs/dev/entity_ids.md`), and an applet's is a
config id, path segments of the portable filename characters with no
`.` or `..`, so nothing in a name can climb out of a route. A `file`
name's path has no segment that is empty, `.` or `..` (`is_library_path`),
so it stays under the library's folder. A `node` name may carry its
title as words before the uuid, `datalib:node/Ten-Forward-<uuid>`, for a
person reading it; a reader skips the words. A group's or a step's name
carries its config id as words (`datalib:node/slack-ingest-<uuid>`,
`library::group_name`, `library::step_name`), and only the server writes
one: the UI never mints a uuid, so every answer that names a group or a
step by its id names its node beside it (a Sources row's `node`, a log
line's `group_node` and `step_node`, a Library child's `source_node`),
and `/api/entities` answers a group or a step asked for by its id. A kind this build does not know is read as
nothing, never guessed at.

A handle is named as its chip links to it, mostly in a scheme another
app follows, so that clicking an address writes an email; only a kind
with no scheme of its own is `datalib:handle/…`. A handle can be on
several contacts and turns up in every source, so it has no place in
the Library tree: a link of *Home* may name one, as it may a photo.

`datalib:contact_page/<page>` is written by the code that draws its
chip, not here: whoever a contact source's page is about, for a card
with no handle (`docs/dev/chips.md`). The page itself is
`datalib:node/<page>`.

A `datalib://…` link, with the two slashes, is not a name and nothing
reads it. A 🆔 copied before names existed was one
(`datalib://chat/<uuid>?msg=<message>`); pasted now, it opens nothing.
Nor does a `datalib:doc/<page>#<section>` name, which named a page and a
part of it before every part was a node: the Annotations and *Home*
stores' migrations moved the ones they kept to `datalib:node/`, and a
copy elsewhere opens nothing. A name never carries a `#`. Nor do
`datalib:group/<id>` and `datalib:step/<id>`, which named a group and a
step before each had a node: the Annotations and *Home* stores'
migrations moved the ones they kept to the node
(`datalib_uri::retired_config_as_node`), and a copy elsewhere opens
nothing.

## Which library

**A link that leaves the app carries the library it is in**, as a query:
`datalib:node/<uuid>?library=<uuid>`.
The copies that put a name on the clipboard add it
(`ui/src/outsideLink.ts`): the 🔗 on a page or a message, the title
bar's Copy link and Copy name and link, a document or node chip's Copy
name and link, and a 🔗 inside a copied selection. A name inside the app
stays bare, since it is always in the library that drew it. A name in
another app's scheme (a handle's `mailto:`) carries none: that app
opens it. Pasted into
the search box, a link still finds its page
(`docs/user/searching.md`).

The id is a uuid in `<library>/system/library-id`, one line. The
server mints it the first time it opens the library (`http/src/library_id.rs`)
and never changes it, so it survives a library being renamed or moved. A
library copied whole keeps its id; where two libraries on one computer
have the same id, the desktop app opens the first its libraries screen
lists. A link with no library opens in whichever library is open.

## The fixed address

**Each name has a web address on its library's server**: the name after
`/name/`, its query kept.

```
datalib:node/<uuid>?library=<id>   → http://127.0.0.1:8731/name/node/<uuid>?library=<id>
datalib:photo/<uuid>               → http://127.0.0.1:8731/name/photo/<uuid>
```

The UI's router reads it (`ui/src/router/names.ts`), opens the card the
name opens as a tab, and puts the address back to `/`, as a card path
does (`docs/dev/cards.md` § "The URL"). A node is looked up first
(`GET /applet/unified_grid_and_search_index/node/<uuid>`), which says
whether it is a page, a row of one or neither, so the right card opens
with its name. A photo's uuid is its node's, so a photo is looked up the
same way. It opens nothing, and says why, for a link from another
library or a node or photo the index does not hold.

The address lasts as long as the server's address does. `datalib-http`
run by hand listens on `127.0.0.1:8731` (or `DATALIB_BIND`), so a
bookmark keeps working; a browser that has no session yet is asked for
the server's token, as for any page. The desktop app's server takes a new
port each launch, so there the `datalib:` link is the address that lasts.

## Opening a link from another app

The desktop app registers the `datalib` scheme with macOS (Tauri's
deep-link plugin, `datalib/tauri/tauri.conf.json`), so clicking a
`datalib:` link anywhere opens Datalib. The shell
(`datalib/tauri/src/deep_link.rs`) reads only a `datalib:<kind>/<id>` of
plain characters and a `library` that is a uuid, finds the library, and
sends the main window to that library's `/name/` address. What the name
means is the page's to read.

- **The link's library is open**, or the link names none and a library
  is open: the window goes to the address.
- **The link names another library on this computer**: a dialog asks
  whether to open it, saying which library it closes. Only on Open does
  the app switch, since any app or web page can hand macOS a `datalib:`
  link.
- **No library here has that id**, or the link names none and none is
  open: a dialog says so, and nothing opens.
