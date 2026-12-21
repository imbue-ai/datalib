# Gmail, Fastmail, Apple Mail and mbox (`email`)

## Apple Mail (Local)

`type = "email"` with an `apple_mail` table — every account of the Mail
app on a Mac, read from Mail's own folder, `~/Library/Mail`. Copies
every message Mail has downloaded, with its mailboxes (a Gmail account's
labels among them), whether it was read, flagged or answered, and its
attachments. No sign-in, and nothing is fetched from the mail server.

macOS protects Mail's folder. In the app, choose it with the picker in
the "Apple Mail" form — that is what grants Datalib access (Cmd-Shift-G
in the dialog reaches `~/Library/Mail`). A terminal running
`datalib-pipeline` needs Full Disk Access instead (System Settings → Privacy
& Security).

`apple_mail.path` is Mail's folder (`~/Library/Mail` unless set; a
copy of it, or the `V10` folder inside it, works too). Every account
that holds mail is copied, each under its own id. To copy just one, set
`apple_mail.account` to its folder's name under `~/Library/Mail/V10`;
beside it, `account_id` (default `apple_mail_` and the start of Mail's
id for it), `display_name` (default the `account_id`), `email_address`
(unset) and `is_personal` (true) describe that account.
`only_extract_labels` and `whole_threads` work as for an
[mbox](#email-mbox-or-jmap).

### Limitations

- **The copy holds only what the Mail app has already downloaded.** A
  message Mail lists but has not downloaded yet is left out, and is
  counted in a warning on the source, until a later sync finds the file.
  Cause: the format. This method reads Mail's own folder and never asks
  the mail server for anything. What changes it: let Mail finish
  downloading, then sync again.
- **Some attachments are missing, most of them calendar invitations.**
  Mail keeps some attachments in separate files and never downloads
  others. A part with no file is left empty in the stored message, and
  the email gets a warning naming the parts. On one measured Gmail
  account, nine in ten of the missing parts were calendar invitations.
  Cause: the format (what Mail chose to keep). Nothing in Datalib
  changes it.
- **By default every account in Mail is copied, and none of them knows
  your address.** Each account is filed under an id made from Mail's
  folder name (`apple_mail_1f0b8a52`), because Mail's folder does not
  record the account's address. So `from:me` and `to:me` do not find
  your mail from this source alone. Cause: the format. What changes it:
  set `apple_mail.account` to one account's folder name and
  `apple_mail.email_address` to its address (one source per account), or
  mark your address as you on a contact.
- **There is no `since`: everything Mail holds is copied.** Cause:
  Datalib's implementation (this method has no window setting).
  `only_extract_labels` narrows it by mailbox.
- **`blob_size_limit_bytes` is ignored.** Every message is stored whole,
  however large. Cause: Datalib's implementation (only the Gmail and
  JMAP methods read that setting). Nothing changes it.
- **A Gmail or Fastmail account read through Mail is a separate copy
  from the same account read through its own API.** Mail keeps no Gmail
  message or thread ids, so the two never merge into one set of rows,
  and a message sent to two of your accounts is copied once for each.
  Cause: the format. Nothing changes it; give each its own source.
- **A conversation is Mail's grouping, not Gmail's or the server's.**
  Messages are grouped into threads by Mail's own conversation number. A
  message Mail put in no conversation is a thread on its own. Cause: the
  format.
- **Deletions are seen on the next sync.** A message Mail no longer
  lists, or marks deleted, leaves the copy, unless some message file
  failed to read in that sync. The mail of an account the source does
  not copy (once `apple_mail.account` names another) stays as it was.
  `when_deleted_upstream` is not offered.
  Cause: Datalib's implementation (only `claude` and `chatgpt` offer
  it).
- **Read, flagged and answered marks, and moves between mailboxes, are
  seen on the next sync.** Mail's index is read whole every sync. Cause:
  the format. Nothing else is needed.

### Reading the copy

One rendered document is one email conversation (thread) in one
account. Its nodes are `kind = "Email Thread"` for the document
and `kind = "Email"` for each message. A Google Talk chat Gmail kept
as an email (label `Chat`, from before 2013) also has a
`kind = "Google Talk Message"` node for each line said, after its
email's node. Each account and each label is
also a place in the containers tree (`Email Account`, `Email Label`).
The render step's `only_render_labels` (unset: every thread) limits
which threads render; it does not limit the download. No time series or
occurrences.

## Email (mbox or JMAP)

`type = "email"` — a Google Takeout `.mbox` on disk (`mbox`), **or** a
JMAP server other than Fastmail through latchkey (`jmap`). Mirrors mail
messages and their attachments. [Gmail](#gmail), [Fastmail](#fastmail)
and [Apple Mail](#apple-mail-local) have sections of their own; this one is the
other two routes into the same source. The Add source form has no form
for these two: write the table in the config editor.


**A Takeout `.mbox`.** Google Takeout's **Mail** product is a single
`.mbox` file; see [Google Takeout](google_takeout.md#google-takeout) for requesting one.
Point an `mbox` table's `path` at the folder holding the export's
`.zip` or `.tgz` parts as Google sent them (no need to unpack them), or,
unpacked, at the `.mbox`. No credentials. The rest of the `mbox` table
names the account the mail is filed under: `account_id`, `display_name`
(default the `account_id`), `email_address` (unset) and `is_personal`
(true). With no `account_id`, the first sync makes one from the last part
of `path` without its extension, lowercase with underscores (`takeout`
for one `.zip` or `.tgz`), and later syncs keep it, so `path` can move to
a newer export in another folder. The account is part of every email's
id: set `account_id` to have it survive a reset of the ingest step too,
or when `path` moves to another person's mail.

**Another JMAP server.** Any RFC 8620/8621 server works the way
Fastmail does. Register its host as a latchkey service and store the
credential it takes (the service name is only a label):

```sh
latchkey services register mail-example --base-api-url="https://mail.example.com/"
latchkey auth set mail-example -H "Authorization: Bearer $(pbpaste)"
```

The server's `downloadUrl`, where the messages themselves come from,
may be on another host (Fastmail's is `www.fastmailusercontent.com`),
which needs a credential too. Then use a `jmap` table with
`hostname = "mail.example.com"`. Fastmail is the one that is built in.
The `jmap` table also takes `account_id` (default the session's primary
mail account) and `blob_download_concurrency`, how many messages are
downloaded at once (8 unless set).

A source takes one way in: a `gmail`, `jmap`, `mbox` or `apple_mail`
table. The one pair allowed is an `mbox` beside `gmail`, a Takeout for
the Gmail download to start from ([Gmail](#gmail)); any other pair is
refused when the config loads. To copy one account two ways, add two
sources.

Every way into mail takes these, beside its own table:

- `only_extract_labels` (unset: everything): copy only messages under
  any of these labels or mailboxes, each named by its full path
  (`Work/Projects`); a nested label must be listed itself. With Gmail a
  label may also be named by Gmail's id for it (`INBOX`, `Label_7`),
  and `UNREAD` keeps the unread mail.
- `whole_threads` (true unless set): with a label filter, a message the
  filter keeps brings the rest of its thread.
- `common.blob_size_limit_bytes` (unset: no limit): for Gmail and JMAP,
  a message larger than this is kept without its body.

The render step takes `only_render_labels` (see
[Reading the copy](#reading-the-copy)) and
`outlink_format`, `"gmail"` or `"fastmail"`, for a ↗ link to that web
app (unset: no link).

### Limitations

These apply to an `.mbox` file or Takeout read with an `mbox` table.
For a JMAP server other than Fastmail, see the Fastmail section below:
everything there applies, and two more points are at the end of this
list.

- **An mbox is a snapshot: nothing newer than the export is ever in
  the copy.** The file is read again only when it, or the settings,
  change. Cause: the format. What changes it: a new export in its place,
  or the [Gmail](#gmail) method, which can start from the Takeout.
- **A deletion is noticed only when a later read of every file no
  longer finds the message.** If any file failed to read, or a message
  failed to parse, nothing is deleted in that run, and a
  `listing:removed_records` problem counts what is waiting. An empty or
  0-byte file is never read as "the mailbox was emptied". Deleting the
  file is what drops the messages that only it held.
  `when_deleted_upstream` is not offered. Cause: Datalib's
  implementation.
- **Symbolic links in a folder of `.mbox` files are not followed.** A
  link is reported as a `listing:files` problem, and while one is there
  no message is deleted from the copy. The path you configure may itself
  be a link. Cause: Datalib's implementation, for safety: anyone can make
  an export, and a link in one could point at any file on this computer.
- **Narrowing `only_extract_labels` deletes nothing.** Mail already
  copied under a label you stopped asking for stays. Cause: Datalib's
  implementation.
- **An mbox that is not from Gmail has no conversations: every message
  is a document of its own.** Threads come only from Gmail's
  `X-GM-THRID` header. `References` and `In-Reply-To` are not used to
  group messages. Cause: Datalib's implementation. Nothing changes it.
- **An mbox that is not from Gmail shows every message as read, with no
  flags.** Read state and stars come only from Gmail's `X-Gmail-Labels`
  header. `Status:`, `X-Status:` and `X-Keywords:` are not read. Cause:
  Datalib's implementation. Nothing changes it.
- **In an mbox that is not from Gmail, two messages with the same
  `Message-ID` are kept as one.** The first one read is kept; the other
  is dropped without a problem row. A Gmail Takeout is keyed by Gmail's
  own id and does not have this problem. Cause: Datalib's
  implementation.
- **The copy does not know your address unless you set it.** Until
  `mbox.email_address` is set, `from:me` and `to:me` do not find this
  mail. Cause: the format. What changes it: set `mbox.email_address`.
- **There is no `since`, and `blob_size_limit_bytes` is ignored.** The
  whole file is copied, every message whole. Cause: Datalib's
  implementation.
- **Another JMAP server is less tested than Fastmail.** Nothing in the
  test suite replays a real JMAP server's traffic; the JMAP tests use
  hand-written answers in the shapes the standard gives. Cause:
  Datalib's implementation.
- **A JMAP server that does not state `maxObjectsInGet` is read 50
  messages at a time**, which makes a first sync, and every sync after
  the server forgets its change history, slower. Cause: the server
  (RFC 8620 requires it to state the limit). Nothing changes it.

## Fastmail

`type = "email"` — Fastmail's JMAP API through latchkey (`jmap`).
Mirrors mail messages and their attachments.

Fastmail is built into latchkey, including the region-prefixed API
hosts (`phl.api.fastmail.com` and the like) that an account homed in a
regional datacenter gets. The browser flow stores an OAuth token:

```sh
latchkey auth browser fastmail
```

That login can read, change and send mail: Fastmail offers no
read-only scope for it. For read-only access, use an API token instead.
Create one at
[app.fastmail.com/settings/security](https://app.fastmail.com/settings/security)
under **Integrations** → **API tokens** → **New API token**, tick
**Read-only access**, copy it, and paste it into the wizard's **Paste a
credential** form — give it an account name of its own there, or it
replaces the browser login latchkey already holds. From a terminal:

```sh
latchkey --account you-readonly auth set fastmail -H "Authorization: Bearer $(pbpaste)"
```

and name the same account in the source.

Use a `jmap` table with `hostname = "api.fastmail.com"`. Fastmail's
contacts and calendars are separate sources — see [Fastmail
Contacts](contacts.md#fastmail-contacts) and [Fastmail Calendar](calendar.md#fastmail-calendar).

### Limitations

- **By default every mailbox is copied, with no time limit.** There is
  no `since` for JMAP: setting one is refused. Cause: Datalib's
  implementation. What changes it: `only_extract_labels` narrows it to
  the mailboxes you name; with `whole_threads`, a message in one of them
  also brings the rest of its conversation, whatever mailbox it is in.
- **A sync after more than about two weeks away lists the whole account
  again.** Fastmail keeps less than two weeks of change history. When it
  can no longer say what changed, the next sync asks for every
  message's envelope again, which took about an hour on a measured
  277,000-message account. Messages already stored are not downloaded
  again. Cause: the service's API (`Email/changes` answers
  `cannotCalculateChanges`). What changes it: syncing at least weekly.
- **Edits are seen on the next sync.** A message's flags, read state
  and mailboxes are read again whenever Fastmail reports the message
  changed. Cause: the API (`Email/changes`). The message itself never
  changes in JMAP.
- **Deletions are seen on the next sync, and the copy then deletes the
  message.** `when_deleted_upstream` is not offered. Cause: Datalib's
  implementation (only `claude` and `chatgpt` offer it).
- **In the raw store, Fastmail rows have no To, Cc, In-Reply-To or
  References columns, and the rendered thread draws no "reply to"
  links between its messages.** The download asks Fastmail for the
  sender, subject and dates but not for those four fields, so
  `emails.to_json`, `emails.cc_json`, `emails.in_reply_to` and
  `emails.references_header` are NULL, and render, which links a reply
  to its parent by `in_reply_to`, finds nothing to link. The rendered
  recipient line is not affected: it is read from the stored message.
  Cause: Datalib's implementation (an accidental gap). What changes it:
  read the headers from the stored `.eml`. Nothing in the settings
  changes it.
- **Muted conversations may not show as muted.** The copy reads JMAP's
  `$muted` keyword, but no Fastmail account tried so far held one, so
  whether Fastmail reports it is not known. Cause: the API (a draft
  standard).
- **The message body arrives after the envelope.** Each sync first
  stores what each message is (sender, subject, mailboxes), then
  downloads the full messages, eight at a time. Until a message's
  `.eml` is stored, its rendered entry shows "(unknown sender)" and no
  body. Twenty download failures in a row stop that phase for the run,
  and the step ends `incomplete`; the next sync downloads the rest.
  Cause: the API (no bulk download). What changes it:
  `jmap.blob_download_concurrency`.
- **A message larger than `blob_size_limit_bytes` is kept without its
  body and attachments**, with a warning. Cause: Datalib's setting.
  Raising the limit has the next sync download what now fits.
- **No ↗ link to Fastmail's web app unless the render step sets
  `outlink_format = "fastmail"`.** Cause: Datalib's implementation (the
  render step does not know the server).

## Gmail

`type = "email"` — the Gmail API through latchkey (`gmail`). Mirrors
mail messages and their attachments, with deletions and label changes
as events.

The least setup of any web source. Gmail is built into latchkey; one
command opens a browser, you sign in and allow Datalib to read your mail
(only to read it), and latchkey keeps the OAuth token:

```sh
latchkey auth browser google-gmail --scopes https://www.googleapis.com/auth/gmail.readonly
```

The first time, latchkey needs an OAuth client to sign in with:
[your own Google OAuth client](#your-own-google-oauth-client).

Once `google-gmail` holds more than one Google account (work and
personal, say), name the one this source copies; with two held and
none named, the sync is refused rather than copy the wrong mailbox:

```toml fragment
[steps.params.latchkey_settings]
account = "you@gmail.com"
```

Use a `gmail` table on the ingest step. With a Takeout
of the same account, the first sync downloads only what is newer than
it: put the folder holding the Takeout's `.zip` or `.tgz` parts (or,
unpacked, its `Mail` folder) beside the `gmail` table,

```toml fragment
[steps.params.mbox]
path = "~/Downloads/gmail-takeout"
```

or answer "Start from a Takeout?" in the Gmail form. The Takeout alone
is the no-credentials route — see [Email](#email-mbox-or-jmap).

Beside `gmail`, the Takeout's mail is filed under the account Gmail
signs in as, so the `mbox` table's `account_id`, `display_name`,
`email_address` and `is_personal` are refused. A message with no Gmail
id on its `From ` line is not from this account's Takeout and is left
out, with a `skipped:takeout` problem. The Takeout is read again only
when its files, the account or `only_extract_labels` change; deleting
it, or removing the `mbox` table, deletes nothing from the copy.

To mirror only recent mail, set `since` in the `gmail` table: a day
(`"2026-09-01"`), an RFC 3339 instant, or an offset from the sync
(`"-30d"`); unset is every message. The first sync
then lists only the mail after it, which takes minutes where a whole
mailbox takes hours. An earlier `since` brings the older mail in on the
next sync.

The `gmail` table's other settings: `quota_units_per_minute` (5000
unless set), the most of Gmail's quota a minute the download spends;
`message_budget` (unset: no limit), which ends a run after that many
messages and leaves the rest for the next; `account_id` and
`email_address` (default the address Gmail reports) and `display_name`
(default the `account_id`), for the account; and `user_id` (`me`, the
signed-in account; another address only under domain-wide
delegation). `only_extract_labels`, `whole_threads` and
`common.blob_size_limit_bytes` are as for [an mbox](#email-mbox-or-jmap).

### Different labels to different depths

One `since` has to suit the whole source. To fetch each part of the
mailbox as far back as it is useful, say all of the Inbox but only 90 days
of Sent, write `fetch` sections in the config. **The Add source form cannot
write these; see below.**

```toml fragment
[[steps.params.gmail.fetch]]
labels = ["Inbox"]

[[steps.params.gmail.fetch]]
labels = ["Sent"]
since = "-90d"
whole_threads = false
```

Each section takes three settings, all optional:

| setting | what it means | unset |
|---|---|---|
| `labels` | the labels this section takes, named as `only_extract_labels` names them | the whole mailbox |
| `since` | the oldest mail this section takes, written as `since` above | all of it |
| `whole_threads` | whether a message under these labels brings the rest of its thread, however old | true |

What is fetched is the **union** of the sections:

- **They only add.** Their order does not matter, and adding one never
  loses mail another reaches.
- **A label in two sections goes as far back as either asks**, and a section
  with no `since` goes furthest. A message that carries labels from two
  sections comes in if either section reaches it.
- **A label that does not exist takes nothing.** It shows as a problem on the
  source, and the other sections still run. If no label in any section
  exists, the sync fails rather than mirror the whole mailbox.
- **`since` bounds the listing, not what happens later**, as the one
  `since` does (see Limitations).
- **An earlier `since` in one section walks only that section's labels on the
  next sync**, and fetches only the mail it newly reaches.

`fetch` replaces `only_extract_labels`, `whole_threads` and `since` in the
`gmail` table, which say the same thing for one section. A source that sets
`fetch` beside any of them does not load, and the error names the keys to
move. Moving them into a section fetches nothing again.

**The Add source form does not support sections.** Add them by editing the
config, either in the Manage tab's config editor or in the file. Reopening
such a source in the form is safe with care:

- The form lists `fetch` among the settings it has no field for, and saving
  keeps your sections exactly as written.
- It has no way to show them, so its "Which mail?" and "How far back?" answers
  read "The whole account" and "Everything" whatever your sections say.
- **Do not choose labels or a start date there.** That writes the older keys
  beside `fetch`, and the source stops loading until you remove one or the
  other.

Only Gmail has sections. Fastmail and other JMAP mail, and an `.mbox` on its
own, take `only_extract_labels` and `whole_threads` for the whole source.

### Your own Google OAuth client

Every Google source signs in through an OAuth client in a Google Cloud
project of your own, and latchkey needs one for each Google service
before its first sign-in. In the Add source form, **Sign in with
browser** says when one is missing and offers to create it or to take
one you made; for Google Drive it takes only one you made, and keeps it
for all four of Drive's services. From a terminal, latchkey can create one, which takes a
few minutes and a Cloud project per service:

```sh
latchkey auth browser-prepare google-gmail
```

Or make one yourself and give it to every Google service at once: in
the Google Cloud console, a project with the Gmail, Google Calendar,
Google People, Google Drive, Google Docs, Google Sheets and Google Slides APIs turned
on, and in it an OAuth client of type **Desktop app**. Then, with its
id and secret:

```sh
for s in google-gmail google-calendar google-people google-drive google-docs google-sheets google-slides; do
  latchkey auth prepare "$s" '{"clientId":"<id>","clientSecret":"<secret>"}'
done
```

Each service is still signed in to on its own, since latchkey asks for
each one's permissions separately.

### Limitations

- **By default the whole mailbox is copied, Spam and Trash included,
  with no time limit.** What changes it: `since`,
  `only_extract_labels`, or `fetch` sections, which give each label its
  own `since`. Cause: Datalib's choice; the API is asked with
  `includeSpamTrash=true`.
- **`since` limits only the listing; older mail still arrives.** A
  message in a conversation that also has newer mail is fetched whatever
  its age (with `whole_threads = true`, the default, under a label
  filter), and an old message that is relabeled is fetched again. Mail
  that a sliding `since` leaves behind stays in the copy.
  Cause: Datalib's implementation, on top of the API (`history.list`
  covers the whole mailbox and has no date filter).
- **A first sync of a large mailbox takes hours.** At the default
  limit of 5000 quota units a minute, Gmail serves about 80 messages a
  minute, so 100,000 messages take about 20 hours, spread over several
  runs; a slow link or large messages bring it lower. Cause: the
  service's API (Gmail's per-user quota: 6000 units a minute, 60 per
  full message). What changes it: a Takeout of the same
  account beside the `gmail` table (only the mail newer than it is
  downloaded), or `since`. Raising `quota_units_per_minute` above 6000
  does not help.
- **Label and read-state changes are seen on the next sync**, at 20
  quota units per changed message. Cause: the API (`history.list`
  reports them).
- **After more than about a week without a sync, changes made in that
  gap are missed.** Google keeps change history for "typically at least
  one week". Past that, the next sync starts listing again but keeps
  what it already holds as it is, so a label or read-state change made
  during the gap is not seen until that message changes again. Cause:
  the API's history retention, and Datalib's choice not to fetch every
  message's labels again. Nothing changes it except syncing at least
  weekly.
- **With `since` or a label filter, a message deleted during such a gap
  stays in the copy for good.** Only a listing of the whole account
  with no `since` and no label filter can find messages that are gone
  without a change record. Cause: Datalib's implementation. What changes
  it: nothing short of resetting the step (`datalib-pipeline reset`).
- **Other deletions are seen on the next sync.** A message deleted
  forever in Gmail leaves the copy. Moving a message to Trash is only a
  label change: it stays, filed under Trash, until Gmail empties the
  Trash. `when_deleted_upstream` is not offered. Cause: the API
  (`history.list` `messagesDeleted`); Datalib's implementation for the
  option.
- **Muted conversations are asked for on every sync**, and a mute or
  unmute shows on the next sync. If that search fails, a message fetched
  in that sync has no muted mark until the next one. Cause: the API
  (muting is not a label; it is the search `is:muted`).
- **A message larger than `blob_size_limit_bytes` is kept without its
  body and attachments**, with a warning, and is fetched again once it
  fits under the limit. Cause: Datalib's setting.
- **A spent daily quota, a refused sign-in or a retry loop that gives
  up stops the fetch for that run.** What was fetched is kept, the step
  ends `incomplete`, and the next sync continues. Cause: the API's
  limits.
- **The same Gmail account read through Apple Mail is a separate copy.**
  See Apple Mail (Local).
- **No ↗ link into Gmail unless the render step sets
  `outlink_format = "gmail"`.** The link searches Gmail for the
  message's `Message-ID` in the first Google account the browser is
  signed in to (`u/0`). Cause: Datalib's implementation.

## The raw store

Every way into mail writes one schema, in
`<data_root>/<source id>/ingest/entities.doltlite_db`, with
`blobs.sqlite` beside it. Fastmail and other JMAP
servers send JMAP's own objects; the Gmail API, Apple Mail and mbox
files are made to look like them, so `payload` is a JMAP-shaped **envelope**: who,
when, subject, labels. **There is no body in the envelope.** The message
itself, headers, body and attachments, is the original RFC 5322 `.eml`,
stored whole in `blobs.sqlite`. To show a line of a message without
opening that, read `emails.preview`.

**Which id is which, for Gmail:**

| you have | it is in the mirror as |
|---|---|
| a message id from the Gmail API or a Gmail URL (`18f2a3b4c5d6e7f8`) | `emails.id`, in lowercase hex zero-padded to 16 digits |
| a thread id from the Gmail API or a Gmail URL | `emails.thread_id`, `threads.id`, in the same padded hex |
| a message or thread id in decimal (Takeout's `From ` line or `X-GM-THRID`) | the same number in hex: `printf('%016x', <decimal>)` |
| a label id (`INBOX`, `Label_7`) | `mailboxes.id` = `gmail:<account id>:<label id>` |
| a `Message-ID:` header | `emails.message_id`, without the angle brackets |

A Gmail id is padded so that the text sorts as the number does; the
API spells an id from Gmail's first months with only 15 digits, and the
mirror adds the leading zero. `listed_messages.id` and
`thread_members.id` keep the API's own spelling. `label_ids` is set
only on a message the Gmail API has answered for, so it is NULL for
Fastmail, for Apple Mail, for an mbox, and for a message a Takeout seeded until the
next sync asks Gmail for its labels.

**From the mirror's spelling to the API's, and back.** The Gmail API and
Gmail's URLs write an id without leading zeros; the mirror pads it to
16 digits. In SQL:

```sql
-- the API's spelling of each message's id and thread id
SELECT id, ltrim(id, '0') AS api_id, ltrim(thread_id, '0') AS api_thread_id
  FROM emails;
-- a message by the id the API gave, bound to the ?
SELECT * FROM emails WHERE id = substr('0000000000000000' || lower(?), -16);
```

To open a message in Gmail, link to
`https://mail.google.com/mail/u/0/#search/rfc822msgid:` followed by its
`message_id`, percent-encoded: the link the app's own ↗ uses. `u/0` is
the first Google account the browser is signed in to.

**Getting the message.** Join `email_blobs` on the email, then
`cas_objects` in `blobs.sqlite` on its `blake3`. The row's
`content_type` is `message/rfc822` and `bytes` is the message as the
server sent it. Its headers are raw: folded across lines and, for
anything not ASCII, RFC 2047-encoded (`=?UTF-8?B?…?=`). Hand the bytes
to a mail parser rather than reading headers by hand. For Gmail and
JMAP, an `.eml` larger than the source's `blob_size_limit_bytes` is not
stored; its `email_blobs.blake3` stays NULL and a warning in `problems`
says so. The mbox and Apple Mail methods store every message whole. The
sender and the body are only in the `.eml`, so a message without one has
neither here.

**Who "me" is.** The account's own address is `accounts.email_address`.
It is set for Gmail, and for JMAP when the sign-in name is an address;
for mbox and Apple Mail, only when the config sets it. The messages you
sent:

```sql
SELECT e.id, e.subject, e.received_at
  FROM emails e JOIN accounts a ON a.id = e.account_id
 WHERE a.email_address IS NOT NULL
   AND EXISTS (SELECT 1 FROM json_each(e.from_json) f
                WHERE lower(json_extract(f.value, '$.email')) = lower(a.email_address))
 ORDER BY datetime(e.received_at) DESC;
```

**Which id is which, for mbox and Apple Mail.** A message's `emails.id`
from an mbox that is not Gmail's is its `Message-ID` without angle
brackets, or the blake3 of the `.eml` when it has none. From Apple Mail it is
`<account id>:<Message-ID>`, or `<account id>:<blake3 of the .eml>`, and
its `thread_id` is the `emails.id` of the earliest message in Mail's
conversation.

**Labels are split two ways**, the way JMAP models them. A label that
files mail (Inbox, Sent, a label you made, the inbox categories) is a
row in `mailboxes`, and an email's labels are its `email_mailboxes`
rows (also `payload -> '$.mailboxIds'`). A label that is a flag is a
keyword in `email_keywords` (also `payload -> '$.keywords'`). Whether
a message was read, and whether its thread is muted, is its row in
`read_marks`:

| Gmail | in the mirror |
|---|---|
| `UNREAD` | `read_marks.read` = 0 (and 1 without it) |
| `STARRED` | keyword `$flagged` |
| `IMPORTANT` | keyword `$important` |
| `INBOX`, `SENT`, `DRAFT`, `TRASH`, `SPAM` | a mailbox with `role` `inbox`, `sent`, `drafts`, `trash`, `junk` |
| `CATEGORY_*`, your own labels | a mailbox with no role |
| muted (no label: the search `is:muted`) | `read_marks.muted` = 1 (and 0 without it) |

For Gmail, `emails.label_ids` puts them back together: every label id
the message carries, as the API spells them, `STARRED` and `IMPORTANT`
included, as a sorted JSON array (`["INBOX","STARRED"]`). `UNREAD` is
not among them: it is in `read_marks`.
`EXISTS (SELECT 1 FROM json_each(label_ids) WHERE value = 'INBOX')`
asks whether a message is in the inbox.

**Traps.**

- **`received_at` is not Gmail's receipt time.** For Gmail, Apple Mail and mbox it
  is the message's own `Date:` header (Gmail's receipt time only when
  the header is missing or unreadable), and `sent_at` is the same
  value. For JMAP it is when the server received the message. Either
  way it keeps the sender's UTC offset, so **text order is not time
  order**: compare and sort with `datetime(received_at)`.
- **A label filter keeps whole threads.** With `only_extract_labels`
  set, a message the filter keeps brings every other message of its
  thread, whatever its labels or age, so a conversation whose start was
  archived out of the inbox is all there. A thread none of whose
  messages the filter keeps any more goes. A source with
  `whole_threads = false` keeps only the matching messages; then
  `threads.email_count` (what the mirror holds) can be less than
  `threads.upstream_email_count` (what the service has), and that is a
  thread held in part.
- **An email's blob id is not the CAS key for JMAP** (it is JMAP's own
  blob id). Always go through `email_blobs.blake3`, joined on
  `email_blobs.owner_id`.
- **`emails.preview` is for showing, not for searching or quoting.**
  Gmail's snippet and a JMAP server's preview are cut where the service
  chose and may skip part of the message, and it is NULL for a message
  whose `.eml` is not held yet. For the text itself, read the `.eml`.
- **A muted thread is any of its messages being muted.** Muting belongs
  to a thread, and the mark is on each email: ask
  `EXISTS (SELECT 1 FROM read_marks r JOIN emails e ON e.id = r.id
  WHERE e.thread_id = ? AND r.muted = 1)`.

### Is the copy complete?

Three checks, in this order.

1. **What the last sync could not do.** Every listing, phase or message
   that failed is a row in `problems` until a later sync does it.

   ```sql
   SELECT severity, reason, scope_key, sample
     FROM problems
    WHERE severity IN ('error', 'warning')
    ORDER BY scope_key;
   ```

   The `scope_key` says what is missing:

   | `scope_key` starts with | means |
   |---|---|
   | `listing:` | a listing failed (`Mailbox/get`, `Email/changes`, `Email/query`, `messages.list <label>`, `messages.list threads`, `messages.list muted`, `mbox <file>`, `files`). Mail may exist upstream that the copy has not heard of. `listing:removed_records` (mbox) counts deletions held back |
   | `phase:` | a whole phase stopped early (`Email/get`, `eml_download`, `messages.get`, `apple_mail_files`). The sample says how many were fetched and how many are left |
   | `listed_messages:` | one message that would not fetch (JMAP, Gmail) |
   | `email_blobs:` | one `.eml` that would not download (JMAP), or one over the size limit (`reason = 'over_size_limit'`) |
   | `emails:` | one message stored with something missing (Apple Mail: attachment parts Mail never downloaded) |
   | `skipped:` | messages that would not parse (`skipped:mbox:…`, `skipped:apple_mail`), or Takeout messages with no Gmail id (`skipped:takeout`) |
   | `config:` | a label in `only_extract_labels` that the account does not have |

2. **What is still owed (Gmail and JMAP only).** A message upstream has
   named is owed until its row holds the version it was named at:

   ```sql
   SELECT count(*) AS messages_owed
     FROM listed_messages l
     LEFT JOIN listed_messages_bookkeeping b ON b.id = l.id
    WHERE b.fetched_at_utc IS NULL OR b.held_version IS NOT l.version;
   ```

   And a message whose full `.eml` is not stored yet (this also counts
   those kept out by `blob_size_limit_bytes`, which have an
   `over_size_limit` problem):

   ```sql
   SELECT count(*) AS emls_missing
     FROM emails e
    WHERE NOT EXISTS (SELECT 1 FROM email_blobs b
                       WHERE b.owner_id = e.id AND b.blake3 IS NOT NULL);
   ```

   Whether the listing itself has finished: with no label filter,
   `messages_listings` has a `*` row once the whole account has been listed;
   with one, a row per label or mailbox id, plus `#threads` once the
   conversation index is whole. A missing row means messages exist that
   are not even listed yet:

   ```sql
   SELECT id FROM messages_listings;
   ```

3. **For mbox and Apple Mail**, which keep no listing, read the newest
   run instead: `ok` means it ran to its end, and what failed along
   the way is in `problems`.

   ```sql
   SELECT status, started_at_utc, finished_at_utc, summary
     FROM sync_runs ORDER BY run_id DESC LIMIT 1;
   ```

   For an mbox, `ingested_files` holds an `email/mbox_read` row set
   only after a clean read of every file. For Apple Mail, a
   `phase:apple_mail_files` problem counts the messages Mail has not
   downloaded.

### `accounts`

One row per mail account the source mirrors.

| column | what it holds |
|---|---|
| `id` | JMAP's account id; for Gmail the configured `account_id`, by default the address Gmail reports; for mbox the configured `account_id`, by default the one the store already holds, else the last part of `mbox.path` without its extension, lowercase with underscores (`takeout` for one `.zip` or `.tgz`); for Apple Mail `apple_mail_` and the start of Mail's account UUID, unless `apple_mail.account_id` is set |
| `payload` | the account object (JMAP's; for Gmail `{id, name, email, isPersonal, _source}`, where `_source` names the API it came from) |
| `name` | its display name |
| `email_address` | the address it signs in as: Gmail's, a JMAP server's sign-in name on the personal account when that is an address, the one mbox's or Apple Mail's config sets; NULL when none is known |
| `is_personal` | 1 for the person's own account, 0 for a shared one |
| `is_read_only` | 1 if the server says it is read-only |

### `mailboxes`

One row per mailbox or label.

| column | what it holds |
|---|---|
| `id` | JMAP's mailbox id; for Gmail `gmail:<account id>:<label id>`; for a Takeout label known only by name, and for every Apple Mail mailbox, `mbox-` and a hash of the name |
| `payload` | the mailbox object; for Gmail `{id, name, role}`. Its message counts are in `volatile_payload` |
| `account_id` | the `accounts.id` it belongs to |
| `name` | its name; for a Gmail label, a Takeout label and an Apple Mail mailbox, the full path (`Work/Projects`) |
| `parent_id` | the parent mailbox's id, for a JMAP mailbox; NULL for the others, which nest only by the `/` in their name, so a level such as `Work` may have no row of its own |
| `role` | `inbox`, `sent`, `drafts`, `trash`, `junk`, `archive`, or NULL; an Apple Mail mailbox may also be `all`, `important` or `flagged`, from the last part of its path |
| `sort_order` | the server's sort order, where it has one |

### `threads`

One row per conversation that has a message in the mirror.

| column | what it holds |
|---|---|
| `id` | the thread id, as `emails.thread_id` spells it |
| `payload` | `{"id", "emailIds"}`: the ids of the emails held for it, oldest first; with `upstreamEmailCount` where that is known |
| `account_id` | the account it belongs to |
| `email_count` | how many emails the mirror holds for it |
| `upstream_email_count` | how many messages the service (or the mbox input) has in it, filter or not; NULL with no label filter, when every thread is whole, and on Gmail and Fastmail until the first walk of the account (below) has finished |

### `emails`

One row per message.

| column | what it holds |
|---|---|
| `id` | the message's id (see "Which id is which") |
| `payload` | the envelope: `id`, `blobId`, `threadId`, `mailboxIds`, `keywords`, `size`, `hasAttachment`, `receivedAt`, `sentAt`, `subject`, `from`, `to`, `cc`, `messageId`, `inReplyTo`, `references`; for a message the Gmail API answered for, also `_source: {"via": "gmail.googleapis.com"}`; for an mbox message that had an `X-Gmail-Labels:` header, `_source: {"xGmailLabels": {"header", "at"}}`, the header exactly as written and the byte offset it was cut from, since the stored `.eml` leaves it out so that a relabel does not change it. JMAP's has no `to`, `cc`, `inReplyTo` or `references`, which the download does not ask for, and has `attachments`, JMAP's list of the message's parts |
| `account_id` | the account it belongs to |
| `thread_id` | its thread: Gmail's thread id in the same padded hex as `id`; JMAP's own thread id; for an mbox message with no `X-GM-THRID`, its own `id` |
| `message_id` | its `Message-ID:`, without angle brackets |
| `in_reply_to` | its `In-Reply-To:`, without angle brackets; NULL for JMAP (read the `.eml`) |
| `references_header` | its `References:`, space-separated, without angle brackets; NULL for JMAP |
| `received_at` | see "Traps": an RFC 3339 time with the sender's offset |
| `sent_at` | its `Date:` header |
| `size_bytes` | the `.eml`'s size in bytes |
| `subject` | the subject, decoded |
| `from_json` | the senders, as JSON text: `[{"name": …, "email": …}]` |
| `to_json` | the `To:` addresses, the same way; NULL for JMAP (read the `.eml`) |
| `cc_json` | the `Cc:` addresses, the same way (there is no Bcc column); NULL for JMAP |
| `has_attachment` | 1 if the message has an attachment |
| `label_ids` | Gmail only: its label ids as a sorted JSON array (see "Labels") |
| `preview` | a line of the body as plain text, at most about 256 characters: Gmail's snippet with its HTML entities decoded, a JMAP server's `preview`, or, where those give none, made from the `.eml`. Empty for a message with no text, NULL until the `.eml` is held or if it will not parse. Not in `payload` |

### `email_mailboxes`

Which mailboxes (labels) each email is in. Rewritten whole every time
its email is.

| column | what it holds |
|---|---|
| `id` | `<email id>#<mailbox id>` |
| `email_id` | the `emails.id` |
| `mailbox_id` | the `mailboxes.id` |

### `email_keywords`

Which keywords (flags) each email has, rewritten with it the same way.

| column | what it holds |
|---|---|
| `id` | `<email id>#<keyword>` |
| `email_id` | the `emails.id` |
| `keyword` | `$flagged`, `$important`, or another keyword the server or the mbox file names; never `$seen` or `$muted`, which are in `read_marks` |

### `read_marks`

Whether each email was read and whether its thread is muted, one row per
email, rewritten with it and gone with it. JMAP's `$seen`, Gmail's
`UNREAD` and an mbox's `Unread` label land here and nowhere else, and so
do JMAP's `$muted`, an mbox's `Muted` label and Gmail's `is:muted` search.

| column | what it holds |
|---|---|
| `id` | the `emails.id` |
| `read` | 1 if it was read, 0 if not |
| `read_through` | NULL for email (another source's mark on a whole conversation) |
| `muted` | 1 if it is in a muted thread, 0 if not; NULL where nothing has said yet (Gmail, when the search failed) |

### `email_blobs`

Where each email's `.eml` is in `blobs.sqlite`: one row per email. When
the bytes of an email change, its row is replaced. A relabel in Gmail
does not change them: an mbox message is stored without its
`X-Gmail-Labels:` header (see `emails.payload`).

| column | what it holds |
|---|---|
| `id` | `<email id>#<blob id>` |
| `owner_id` | the `emails.id` |
| `name` | the id of its `.eml`, as `emails.payload ->> '$.blobId'` spells it: blake3 of the bytes for Gmail, mbox and Apple Mail, JMAP's own blob id for JMAP |
| `blake3` | the `cas_objects.blake3` holding the bytes; NULL until they are stored, or when the message was over the size limit |

### `email_remote_media`

Each image, video or background an email's HTML loads from another
host, and its copy in `blobs.sqlite` once a person let it load. An
image nobody let load stays here without bytes and is never fetched.

| column | what it holds |
|---|---|
| `id` | `<email id>#<url>` |
| `owner_id` | the `emails.id` |
| `name` | the URL as it is fetched: absolute, its `&amp;`-style references decoded |
| `blake3` | the `cas_objects.blake3` holding the copy; NULL until a person lets it load and a run fetches it |

### `email_remote_scans`

Which `.eml` each email was read from for its remote images. An email
whose stored `.eml` is not the one named here is read again.

| column | what it holds |
|---|---|
| `email_id` | the `emails.id` |
| `eml_blake3` | the `email_blobs.blake3` it was read from |

### `listed_messages`

Every message the service has named to the download (JMAP and Gmail
API; not mbox), whether or not it has been fetched yet. A message
listed here with no `emails` row, or held at an older version, is still
owed: [building on Datalib](../building_on_datalib.md) § "How fresh is the
mirror?" has the query.

| column | what it holds |
|---|---|
| `id` | the message's id as the service spells it (Gmail's hex id unpadded, JMAP's email id) |
| `version` | the change token that last named it (a Gmail history id, a JMAP state) |

### `messages_listings`

The mailboxes or labels (or `*` for the whole account) whose listing of
messages has run to its end. Until a scope has a row, the download is
still discovering what is in it.

| column | what it holds |
|---|---|
| `id` | a JMAP mailbox id, a Gmail label id, `*`, or `#threads` for `thread_members` |

### `thread_members`

Every message in the account, mirrored or not, and the thread it is
in (Gmail and Fastmail, under a label filter). One walk of the whole
account fills it, and the changes each sync reads keep it current;
`messages_listings` has `#threads` once that walk has finished. It is how the
rest of a kept thread is found, and what `threads.upstream_email_count`
counts.

| column | what it holds |
|---|---|
| `id` | the message's id as the service spells it, as in `listed_messages` |
| `thread_id` | its `threads.id` |
