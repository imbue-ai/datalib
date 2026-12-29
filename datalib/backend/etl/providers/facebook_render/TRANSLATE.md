# Facebook render

What the tables of a mirrored export
([`../facebook/INGEST.md`](../facebook/INGEST.md)) become: six feeds,
and a page for every other file (`src/pages.rs`).

## Incrementality

[`organize.rs`](src/organize.rs) is the list of functions, run by
[`etl/organize`](/datalib/backend/etl/organize/README.md):

| function | once for each | makes |
|---|---|---|
| `placed` | conversation, group post and file | the place it is in, a row of `organize_chats` |
| `place` | place so named | the inbox, the group or the export folder |
| `edited` | posts, and comments | which one each saved version is of, a row of `organize_facebook_versions` |
| `version` | saved version | the version, folded above the text it became |
| `post` | post | its text and its files |
| `post_page`, `gone_post_page` | post, and saved version | the post's document; a version's only where it is the last of a post the export no longer has |
| `comment` | comment | it |
| `reacted` | reaction record | which reaction it is of, a row of `organize_facebook_reactions` |
| `reaction` | reaction | it, from the one or two records of it |
| `feed` | the comments, and the reactions | the document they are in |
| `photos` | album | its description and its photos |
| `album` | album | its document |
| `message` | message | it, with its reactions |
| `conversation` | conversation | its document |
| `people` | the friends | the place they are in |
| `friend` | friend | their card |
| `file` | file no feed draws | its page and its records |
| `unshown` | the store | the warning that names the files with no page |

A new message makes itself and its conversation's own node, for what the
messages add up to. An edit names neither the post nor the comment it is
of, and a new one may be any one's, so `edited` reads every one of them
where there are edits. A record of a file is told from those like it by
how many come before it, so `file` makes all of a file's at once. Each
post, comment and reaction is under the profile's full name, so a name
change builds them all again.

| feed | table | one document per |
|---|---|---|
| posts | `…posts_your_posts_check_ins_photos_and_videos` + `…posts_on_other_pages_and_profiles` + `…groups_group_posts_and_comments` | post: the text, its media as attachments, a `📍 Place — address` line per check-in (the export lists a place twice, with and without its page URL; the one with the URL wins), a life event as a bold title and description, and `— with A, B` for tags |
| albums | `…posts_album` | album: the description first, then every photo in creation order, captioned where the photo has one of its own |
| comments | `…comments_and_reactions_comments` + `…groups_your_comments_in_groups` | the whole feed: the comment, with Facebook's sentence about it in italics beneath, any photo attached and any link |
| reactions | `…comments_and_reactions_likes_and_reactions` | the whole feed: `👍 X liked Y's post.`, with the post's URL |
| friends | `connections_friends_your_friends` | friend, as a contact in one "Friends" group with a "Friends since" field, and their name as their handle |
| Messenger | `messenger_threads` + `messenger_messages` | conversation: each message with its photos, sticker, shared link (`🔗`) and reactions; an unsent one as a note. It sits under the inbox Facebook filed it in, a `Facebook Inbox` node |

A photo of an album is keyed by the album's id and its own, the name of
its file without the extension, so renaming the album, which renames the
folder in every photo's `uri`, keeps it.

Comments and reactions are each one feed, oldest first, because the
export does not say which post they were left on in any form we can
resolve: a comment record has a `title` sentence and no link, a reaction
has a URL to a post that is usually somebody else's.

Reactions come in two shapes at once: `likes_and_reactions.json` is
`label_values` rows (reaction, URL, the target's name, an `fbid`) and
`likes_and_reactions_1.json` is `data[].reaction` rows (reaction, actor,
a `title` sentence). Both files describe the same events, so they are
merged on `(timestamp, reaction)`, taking what each has: the sentence
from one, the URL from the other. The node is keyed on that pair too, so
an export with only one of the files keeps it.

## A page for every other file

A file no feed draws, and the profile and the groups joined, which the
feeds read only for names, is a page (`Facebook Export Page`) through
doc-common's `record_page`, under a node for its top folder
(`Facebook Export Folder`). The page says what the file holds, where its
name does not (`EXPLAINED`), how many records there are and the file's
path in the export. Each record is a node on it, newest first:

- **Its name** is a field that says what it is (`title`, `text`,
  `action`, a `Name` label, the place it is of), or nothing.
- **Its time** is its `timestamp`, else a label such as `Visit time`.
- **Its photo or video** is drawn, and a file the export left out is
  named with "(not in the export)".
- **Every other field** is beside its name in a table (`facts.rs`). The
  walk knows the shapes the export is made of and no file's own fields,
  so a file or a field Facebook adds shows at once. A list of records is
  a table, a list or table of more than 12 is folded under its name, and
  a section of more than 6 fields is a table of its own. A field with no
  value is left out, and the page says so.

**A page is made only of the folders `schema_raw::EXPORT_FOLDERS` names
and, in the security folder, the files `pages.rs` names**, since
`security_and_login_information/` also holds the cookies that sign in to
the account. A file it does not name is in the `unrendered_tables:all`
warning. A field whose name has "cookie" in it is never drawn on any
page: it reads "kept in the raw store, not shown here".

A record has no id of its own, so its node is keyed by its table, time
and name, and its place among those alike in all three.

## Who is who

A person on Messenger is their name, written as a `facebook:name/`
handle; a friend carries the same one. An account deleted since
(`Facebook user`, or an empty name) is `facebook:deleted/<conversation
id>` where the conversation lists it as its one deleted account, the
case of a one-to-one conversation. Where a group lists several, each
message and reaction from one says `Facebook user (one of N deleted
accounts here)` and has no handle: nothing in the export tells them
apart. [`contacts.md`](/docs/dev/contacts.md) has the handle's rules.

## Edits

`posts/edits_you_made_to_posts.json` and
`comments_and_reactions/your_comment_edits.json` hold the versions a
post or a comment was saved in — on a real export, the first at the
moment it was posted and the last the text it has now — in the
`label_values` shape, with the text under `Text`. Neither names the post
or comment it is a version of. `edits.rs` ties each version to the most
alike post or comment made no later than it (`similar`'s ratio at least
0.6), keeping versions that share an `fbid` together. A newer export
gives them none: versions tied to one post are that post's, and versions
that match no post are together where each reads like the one before it. A post's text, for
this, is what it says and a life event's description; a mention counts
the same with its `@[…]` markup or without, since an edit writes it one
way and the post the other. The earlier versions fold into one "✎
Another version" just above the text they became; the version that is
the text now is not shown twice. An edit no post or comment matches is
of one the export no longer has: a post of its own, or a comment at its
own time, with its last version shown and a note saying so.

A post's `update_timestamp` is not an edit: on a real export it is the
post's own time on nearly every post. A post on another page carries a
`Last modified`, shown as `Edited <day>` when it is not the day it was
posted.

## Groups

A post in a group (`groups/group_posts_and_comments.json`) is a timeline
post's shape, and sits under its group, a `Facebook Group` node. The
record names its group only in Facebook's sentence about it ("X posted
in Ten Forward Regulars."), so the group is the one
`groups/your_group_membership_activity.json` lists that the sentence
names, the longest first. A group left
since is not listed: the post sits under no group, and a warning says
so. A comment in a group (`your_comments_in_groups.json`) is a comment's
shape plus a `group`, and joins the comments feed.

## Problems

Facebook adds fields without notice, and a field this crate does not read
would otherwise vanish without a word. So every Messenger
message and conversation, post (both shapes), comment, reaction, album
and friend is checked against the keys read, and each other key is a warning
on the document, under the item's own node where it is an item's, with the field, its JSON pointer and — never the value —
its shape: `int`, `string(12 chars)`, `object{a,b}`. A `label_values`
entry whose label is not used is `label_values:<label>`; a
label-less `timestamp_value` that repeats the record's own `timestamp`
is read. Beside those:

| field | severity | means |
|---|---|---|
| `timestamp_ms`, `CoercionFailed` | warning | a message with no usable time |
| `uri` / `reaction`, `UncoveredType` | warning | a media entry with no file, a reaction with no emoji |
| `content`, `NotFound` | warning | the export withholds the message (`is_geoblocked_for_viewer`, `is_unsent_image_by_messenger_kid_parent`) |
| `group`, `NotFound` | warning | a group post whose group the membership file does not name |

A message of a conversation the export does not list is in no document,
and is an error on its raw row (`thread_id`, `NotFound`).

Every table neither a feed nor a page reads (the cookie files, and any
file outside `schema_raw::EXPORT_FOLDERS`) is counted in one
`unrendered_tables:all` warning, naming a few.

Counting them over a real export says what to build next:

```sh
datalib-doltlite -readonly <root>/<source id>/render_markdown/indexed_markdown.doltlite_db \
  "SELECT p.severity, p.code, n.name, count(*) FROM problem_nodes p
     JOIN datalib_nodes n ON n.uuid = p.uuid GROUP BY 1,2,3 ORDER BY 4 DESC"
```
