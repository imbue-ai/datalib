# Facebook render

What the tables of a mirrored export
([`../facebook/INGEST.md`](../facebook/INGEST.md)) become, in six feeds
(`src/processor.rs`):

| feed | table | one document per |
|---|---|---|
| posts | `…posts_your_posts_check_ins_photos_and_videos` + `…posts_on_other_pages_and_profiles` + `…groups_group_posts_and_comments` | post: the text, its media as attachments, a `📍 Place — address` line per check-in (the export lists a place twice, with and without its page URL; the one with the URL wins), a life event as a bold title and description, and `— with A, B` for tags |
| albums | `…posts_album` | album: the description first, then every photo in creation order, captioned where the photo has one of its own |
| comments | `…comments_and_reactions_comments` + `…groups_your_comments_in_groups` | the whole feed: the comment, with Facebook's sentence about it in italics beneath, any photo attached and any link |
| reactions | `…comments_and_reactions_likes_and_reactions` | the whole feed: `👍 X liked Y's post.`, with the post's URL |
| friends | `connections_friends_your_friends` | friend, as a contact in one "Friends" group with a "Friends since" field, and their name as their handle |
| Messenger | `messenger_threads` + `messenger_messages` | conversation: each message with its photos, sticker, shared link (`🔗`) and reactions; an unsent one as a note. It sits under the inbox Facebook filed it in, a `Facebook Inbox` node |

Comments and reactions are each one feed, oldest first, because the
export does not say which post they were left on in any form we can
resolve: a comment record has a `title` sentence and no link, a reaction
has a URL to a post that is usually somebody else's.

Reactions come in two shapes at once: `likes_and_reactions.json` is
`label_values` rows (reaction, URL, the target's name, an `fbid`) and
`likes_and_reactions_1.json` is `data[].reaction` rows (reaction, actor,
a `title` sentence). Both files describe the same events, so they are
merged on `(timestamp, reaction)`, taking what each has: the sentence
from one, the URL from the other.

Every post, comment and reaction is written under the profile's full
name, and every document declares the profile row beside its own, so a
name change renders them all again.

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
0.6), keeping versions that share an `fbid` together. A post's text, for
this, is what it says and a life event's description; a mention counts
the same with its `@[…]` markup or without, since an edit writes it one
way and the post the other. The earlier versions fold into one "✎
Another version" just above the text they became; the version that is
the text now is not shown twice. An edit no post or comment matches is
of one the export no longer has: a post of its own, or a comment at its
own time, with its last version shown and a note saying so. Every post
(and the comments feed) reads every edit row, since a new edit may be
any one's.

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
names, the longest first; a group post reads those rows. A group left
since is not listed: the post sits under no group, and an info row says
so. A comment in a group (`your_comments_in_groups.json`) is a comment's
shape plus a `group`, and joins the comments feed.

## Problems

Facebook adds fields without notice, and a field this crate does not read
would otherwise vanish without a word. So every Messenger
message and conversation, every post (both shapes) and every comment
is checked against the keys read, and each other key is a warning
in `problems`, on the document and at the item's own section
(`item_uuid`), with the field, its JSON pointer and — never the value —
its shape: `int`, `string(12 chars)`, `object{a,b}`. A `label_values`
entry whose label is not used is `label_values:<label>`; a
label-less `timestamp_value` that repeats the record's own `timestamp`
is read. Beside those:

| field | severity | means |
|---|---|---|
| `timestamp_ms`, `CoercionFailed` | warning | a message with no usable time |
| `uri` / `reaction`, `UncoveredType` | warning | a media entry with no file, a reaction with no emoji |
| `is_geoblocked_for_viewer`, `is_unsent_image_by_messenger_kid_parent` | warning | the export withholds the message |
| `message`, `Noted` | info | a message with nothing to show; the sample lists its keys |
| `participants`, `Noted` | info | several deleted accounts in one conversation |
| `sender_name`, `Noted` | info | a sender the participants do not list, once per sender |
| `Text`, `Noted` | info | an edit of a post or comment the export no longer has |
| `title`, `Noted` | info | a group post whose group the membership file does not name |

Every table no feed reads (photos and videos outside posts and albums,
places, search history and more) is counted in one
`unrendered_tables:all` info row, naming a few.

Counting them over a real export says what to build next:

```sh
datalib-doltlite -readonly <root>/<source id>/render_markdown/indexed_markdown.doltlite_db \
  "SELECT severity, field, sample, count(*) FROM problems GROUP BY 1,2,3 ORDER BY 4 DESC"
```
