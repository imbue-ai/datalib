# LinkedIn (`linkedin`)

## LinkedIn

`type = "linkedin"` — LinkedIn's "Get a copy of your data" export
(`export`). Mirrors messages, your posts and comments, the skills on
your profile, and connections as contacts. The rest of the export is
stored but not searchable, and a note on the source's Manage row
names those tables.

**Settings & Privacy** → **Data privacy** → **Get a copy of your
data**, request the full archive, and unzip it when the email arrives
(it can take a day):

```sh
unzip ~/Downloads/Complete_LinkedInDataExport_*.zip -d ~/backups/LinkedInDataExport
```

Point `export.path` at that directory, and unzip each newer export into
an empty one in its place: unzipped over the old one, a file the new
export dropped stays and is read again as current.

Connections come without photos: the export has none, and linkedin.com
shows a profile only to someone signed in.

### Limitations

- **The copy is only as new as the last export you unzipped.** Nothing
  is fetched from linkedin.com: every sync reads the folder of CSVs at
  `export.path` again, so a message, connection or post made after the
  export was requested is not in the copy until you request a new
  export and unzip it there. Cause: the export format (a one-time
  download LinkedIn emails you). Nothing in Datalib changes it.
- **There is no date limit.** The source has no `since` option; every
  row of every CSV in the export is stored, however old. Cause:
  Datalib's implementation (the config has only `export.path`).
- **Only messages, your posts and comments, your skills and your
  connections are searchable.** Every other CSV in the export (logins,
  invitations, reactions, job applications, ad-targeting data, search
  queries, endorsements, recommendations, positions, education and the
  rest) and your long-form articles are stored in the raw store but
  rendered by nothing, so they do not appear in the Library's tree or in search.
  A note on the source's Manage row names the first five of those
  tables and counts their rows. Cause: Datalib's implementation; there
  is no option to turn more on. Read those tables from the raw store
  instead (see "Reading the copy").
- **A file left out of a newer export keeps its old rows.** When the
  newer export has no `Connections.csv` (LinkedIn lets you request a
  subset), the `connections` table keeps what the last export that had
  that file put there, and nothing marks it as old. The same happens
  if you unzip a newer export over the old folder: a file the new
  export no longer has is still on disk and is read again. Cause:
  Datalib's implementation, on purpose, so a partial export does not
  empty the copy. To drop a feed, unzip the new export into an empty
  folder that holds every file you want.
- **Something you deleted on LinkedIn disappears from the copy once a
  newer export without it is read.** Each CSV replaces its table
  whole: a connection you removed, or a message LinkedIn no longer
  exports, is deleted from the copy at the next sync after the new
  export is in place (earlier versions stay in the store's doltlite
  history). `when_deleted_upstream` is not offered. Cause: Datalib's
  implementation.
- **An edited record is a new record.** Most CSVs have no id column, so
  a row's id is a hash of its contents; when a row changes between
  exports (a message's folder, a post's text) the old row is deleted
  and a new one added, and its document id moves with it. Rows with a
  natural key keep their id: a connection is its profile URL, a share
  its `ShareLink`, a skill its name. Cause: the export format gives
  most records no id.
- **Two identical rows become one.** Two rows of a CSV with exactly the
  same values (for example two equal comments on one post whose `Date`
  is blank) share one id and are stored once. In the CSVs keyed on one
  column, rows that share that column are also stored once, the later
  row in the file winning: one job application per `Job Url`, one
  reaction and one instant repost per post `Link`, one followed company
  per `Organization`, one saved item per `savedItem`. Cause: Datalib's
  implementation of the row key.
- **Your own direct messages are not marked as yours.** In messages,
  every sender is named by their LinkedIn profile link, yours included,
  and the export does not say which profile is you, so `from:me` does
  not find your messages; search by your profile link or your name
  instead. Your posts and comments are marked as yours (by your primary
  email address). `to:me` finds no LinkedIn message: the export names
  recipients by name and profile link only. Cause: the export format.
- **Message attachments, subjects and folders are not shown.** A
  message's `ATTACHMENTS`, `SUBJECT` and `FOLDER` columns are kept in
  the raw store but not rendered, and no attachment file is fetched.
  Messages from every folder are rendered alike. Cause: Datalib's
  implementation.
- **A post you only commented on shows a placeholder.** Your comments
  are grouped by the post they were on; when that post is not one of
  yours, the export does not include it, so the thread opens with
  "Original post not included in the LinkedIn export" and a link to
  it. Cause: the export format.
- **Connections have no photo and no exact time.** The export has no
  photos, and "Connected On" is a date without a time, so the grid
  sorts a connection at midnight UTC of that day. A connection's email
  address is there only when that person chose to share it. Cause: the
  export format.
- **Times are read as UTC.** A message's `DATE` ends in `UTC`; a share's
  or comment's `Date` sometimes has no zone and is read as UTC too. A
  row whose date is in any other shape gets no time at all, and a
  problem is recorded on its document. Cause: the export format, read
  by Datalib's implementation.
- **A file that will not read keeps its old rows.** A CSV that is empty
  (0 bytes, or only LinkedIn's `Notes:` preamble with no header row),
  not UTF-8, or not well-formed CSV leaves its table as the last good
  read left it, and a `listing:csv <file>` problem stays until a sync
  reads it. A CSV with a header and no rows does empty its table.
  Cause: Datalib's implementation, on purpose.
- **Two CSVs that map to one table: only the last one is kept.** A
  table is named after the file's path with the trailing `_<digits>`
  LinkedIn adds to some names removed, so two files such as
  `Comments_111.csv` and `Comments_222.csv` (from two accounts' exports
  unzipped into one folder) both go to `comments`, and the second read
  replaces the first. Cause: Datalib's implementation. Keep one
  account's export per source.
- **Symbolic links inside the export are not followed.** A link is
  reported as a `listing:files` problem, and while any part of the
  folder cannot be read, no article is deleted from the copy. Cause:
  Datalib's implementation, for safety.

### Reading the copy

- **What is rendered**: one document per conversation in each
  message-shaped CSV (`messages.csv`, and LinkedIn's AI-assistant
  transcripts `guide_messages.csv`, `learning_coach_messages.csv`,
  `LearningCoachMessages.csv`, `learning_role_play_messages.csv`);
  one document per post of yours, holding the post and your comments on
  it (or per post you only commented on); one contact page per
  connection; and one "LinkedIn skills" page. Grid `kind` values:
  `LinkedIn Chat` and `LinkedIn Message`; `LinkedIn Post` and
  `LinkedIn Post Message`; `Contact`, each under the source's one
  `People` place (kind `People`);
  `LinkedIn Skills` and `LinkedIn Skill`. No time series, no
  occurrences.
- **The raw store** is `<data_root>/<group id>/ingest/entities.doltlite_db`.
  It has no fixed tables: each CSV of the export becomes one table, named
  after its path (`messages.csv` → `messages`, `Email Addresses.csv` →
  `email_addresses`, `Jobs/Saved Jobs.csv` → `jobs_saved_jobs`), with an
  `id` and a `payload` holding the row as `{ "<CSV header>": "<cell>" }`.
  List them with `.tables`. Long-form articles are in `articles`, as raw
  HTML.
- **A conversation** is the rows of one table that share
  `CONVERSATION ID`; the same id in two different tables is two
  conversations.
- **Who is "me"**: your posts and comments are written as "Me" under the
  primary address in `email_addresses` (else the first listed, else your
  name from `profile`).
  In messages nothing marks you: find your messages by your own profile
  link in `SENDER PROFILE URL`.

## The raw store

The LinkedIn store has **no tables of its own** in its fixed shape:
besides the tables every raw store has (`problems`, `sync_runs`,
`sync_scope_state`), its tables are made while the export is read, one
for each CSV file the export holds, plus `articles`. So a store holds
only the tables of the files its exports had, and `.tables` lists them:

```sh
datalib-doltlite -readonly linkedin/ingest/entities.doltlite_db ".tables"
```

```sql
SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name;
```

A table's name is the file's path inside the export, lowercased, with
the extension dropped, every run of characters that is not a letter or
digit made one `_`, and a trailing `_<digits>` dropped (LinkedIn adds
the member's number to some names): `Connections.csv` → `connections`,
`Comments_12345678.csv` → `comments`, `Jobs/Job Applications.csv` →
`jobs_job_applications`, `Receipts_v2.csv` → `receipts_v2`. A name that
would start with a digit gets `t_` in front.

Every such table has the same two columns, and no `_bookkeeping`
sidecar:

| column | what it holds |
|---|---|
| id | the row's key: the natural-key column(s) named below, joined, when the row has them; otherwise a uuid made from the table name and the row's contents |
| payload | the CSV row as JSONB: one key per header, spelled as the header is (`"CONVERSATION ID"`, `"First Name"`), every value a string with spaces trimmed. A header repeated is `"<name> (2)"`, a blank one `column_<n>` |

`articles` is the exception to the CSV shape: one row per `.html` file
under a folder named `Articles`, `id` its path inside the export and
`payload` `{ "file": <that path>, "html": <the file's contents> }`.

**Which id is which**

| upstream | where |
|---|---|
| a connection's profile URL (`URL` in `Connections.csv`) | `connections.id` |
| a share's link (`ShareLink`) | `shares.id` |
| a skill's name | `skills.id` |
| an address (`Email Address`) | `email_addresses.id` |
| a conversation (`CONVERSATION ID`) | the payload's `"CONVERSATION ID"` in `messages` (and the other message tables); not an id of any row |
| a message, a comment, a profile row | none: `id` is a hash of the row |

The tables keyed on a column, and the column: `company_follows`
(`Organization`), `connections` (`URL`), `email_addresses` (`Email
Address`), `instantreposts` (`Link`), `invitations` (`inviterProfileUrl`,
`inviteeProfileUrl` and `Sent At`, joined by the character U+001F),
`jobs_job_applications` and `jobs_saved_jobs` (`Job Url`), `reactions`
(`Link`), `receipts_v2` (`Invoice Number`), `rich_media` (`Media Link`),
`saved_items` (`savedItem`), `shares` (`ShareLink`), `skills` (`Name`).
Every other table, and a row whose key column is empty, is keyed by the
hash.

**Telling "me"**: the export names its owner only in `email_addresses`
(the row whose `Primary` is `Yes`) and `profile`. No message row says
which sender is the owner.

The queries below name tables that exist only once an export with that
file has been read, so they are written as shell commands:

One conversation's messages, oldest first:

```sh
datalib-doltlite -readonly linkedin/ingest/entities.doltlite_db \
  "SELECT payload ->> '\$.DATE' AS date, payload ->> '\$.FROM' AS sender,
          payload ->> '\$.CONTENT' AS text
     FROM messages
    WHERE payload ->> '\$.\"CONVERSATION ID\"' = '2-example-conversation'
    ORDER BY date"
```

The owner's primary address:

```sh
datalib-doltlite -readonly linkedin/ingest/entities.doltlite_db \
  "SELECT id FROM email_addresses WHERE payload ->> '\$.Primary' = 'Yes'"
```

Connections, with the date LinkedIn gives as text (for example "16 Jun 2026"), which does not sort as a date:

```sh
datalib-doltlite -readonly linkedin/ingest/entities.doltlite_db \
  "SELECT id AS profile, payload ->> '\$.\"First Name\"' AS first,
          payload ->> '\$.\"Last Name\"' AS last, payload ->> '\$.\"Connected On\"' AS connected
     FROM connections"
```

The tables a complete export makes, and what one row of each is:

| table | one row is |
|---|---|
| `ad_targeting` | ad-targeting attributes LinkedIn inferred about you |
| `ads_clicked` | an ad you clicked |
| `articles` | an article you published, as HTML |
| `comments` | a comment you left on a post (`Date`, `Link` to the post, `Message`) |
| `company_follows` | a company you follow |
| `connections` | a first-degree connection |
| `education` | a school on your profile |
| `email_addresses` | an address on your account, with `Primary` and confirmed flags |
| `endorsement_given_info`, `endorsement_received_info` | an endorsement you gave, or got |
| `guide_messages`, `learning_coach_messages`, `learningcoachmessages`, `learning_role_play_messages` | a message in a LinkedIn AI-assistant conversation, in the `messages` shape |
| `inferences_about_you` | an attribute LinkedIn inferred about you |
| `instantreposts` | a post you reposted |
| `invitations` | a connection invitation sent or received |
| `job_applicant_saved_screening_question_responses`, `jobs_job_applicant_saved_answers` | a saved answer to a job application's question |
| `jobs_job_applications` | a job you applied to |
| `jobs_job_seeker_preferences` | your job-seeking preferences |
| `jobs_saved_jobs` | a job you saved |
| `lan_ads_engagement` | a LinkedIn Audience Network ad event |
| `languages`, `patents`, `publications`, `positions`, `volunteering` | an entry of that section of your profile |
| `learning` | a LinkedIn Learning course activity |
| `logins` | a sign-in to your account |
| `member_follows` | a member you follow |
| `messages` | a direct message: `CONVERSATION ID`, `CONVERSATION TITLE`, `FROM`, `SENDER PROFILE URL`, `TO`, `RECIPIENT PROFILE URLS`, `DATE`, `SUBJECT`, `CONTENT`, `FOLDER`, `ATTACHMENTS` |
| `phonenumbers` | a phone number on your account |
| `profile` | your profile (one row) |
| `profile_summary` | your profile's counters |
| `reactions` | a reaction you gave a post |
| `receipts_v2` | a purchase receipt |
| `recommendations_given`, `recommendations_received` | a recommendation |
| `registration` | your account's registration |
| `rich_media` | an image or link attached to your content |
| `saved_items` | an item you saved |
| `savedjobalerts` | a saved job alert |
| `searchqueries` | a search you ran |
| `shares` | a post you shared (`Date`, `ShareLink`, `ShareCommentary`, `SharedUrl`, `MediaUrl`, visibility) |
| `skills` | a skill on your profile |
| `verifications_verifications` | a verification on your account |
| `whatsapp_phone_numbers` | a WhatsApp number linked to your account |

A CSV not in this list (LinkedIn adds files) still gets a table, named
the same way and keyed by the hash.

### Is the copy complete?

LinkedIn keeps no record of anything owed: each sync reads the whole
export folder, so the copy is complete when every file in it read.

1. **Files that did not read.** A CSV or article that would not read, or
   a part of the folder that could not be listed, is a `listing:` row in
   `problems`; its table still holds the last good read. Any row here
   means the copy is behind the export on disk:

   ```sql
   SELECT scope_key, severity, sample, changed_at_utc
     FROM problems
    WHERE scope_kind = 'entity' AND scope_key LIKE 'listing:%'
    ORDER BY scope_key;
   ```

   `listing:csv <file>` is a CSV, `listing:articles <file>` an article,
   `listing:files` a folder or link the walk could not read (and while
   it is there no article is deleted). A row clears at the next sync
   that reads the file.

2. **When the export was last read.** The newest `sync_runs` row.
   Each sync makes a commit whose message is `download <source id>:
   files=<n> rows=<n> parse_errors=<n>`; `parse_errors` greater than 0
   means some file did not read:

   ```sh
   datalib-doltlite -readonly linkedin/ingest/entities.doltlite_db \
     "SELECT date, message FROM dolt_log() WHERE message LIKE 'download %' LIMIT 5"
   ```

   The newest commit of the branch `datalib_content`
   (`dolt_log('datalib_content')`) is when the copy last changed.

3. **What the export itself left out.** Whether a table is missing
   because the export never had that file cannot be told from the store:
   a file the export lacks leaves no trace. Compare `.tables` with the
   list in "Reading the raw store", and with the files in `export.path`.

Render's own notes (the "Stored and not searchable" count of tables no
feed reads, a date that would not parse, a skill row with no name) are
in the render step's store, not here.
