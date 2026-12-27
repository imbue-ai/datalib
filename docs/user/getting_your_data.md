# Getting your data

Every source has a page of its own in [`sources/`](#sources), saying
what it mirrors, how to get a copy of your data where the pipeline can
read it (credentials stored in `latchkey`, or an export on disk), what
it can never see, and what its raw store holds. `datalib-step help
<type>` prints a source's page. For the config file and running the
sync, see the [first-time user guide](first_time_user.md); for one
fully-commented config entry per source,
[`all_sources.toml`](config_examples/all_sources.toml).

Every page has the same parts, in this order, and `datalib-step help
<type> <part>` prints one alone:

1. One section per way into the source, each opening with the source's
   `type` and the ingest method it uses, and saying how to sign in or
   export (`setup`). Each has a "Limitations" subsection: what the
   source leaves out by default and can never see, and why
   (`limitations`).
2. One "Reading the copy" subsection, under one of those ways in: the
   documents and nodes the source makes (`reading`).
3. "The raw store": the store's ids and how its records refer to each
   other, example queries, how to check
   the copy owes nothing ("Is the copy complete?", `check`), and every
   table's columns (`tables`). [Reading the raw stores](raw_stores.md)
   has what every store shares.

Each way in opens with the source's `type`, the word that goes in the
config and picks the code that runs, and where the data comes from:
one table on the ingest step, named under the type. `api` is the
product's own API, `export` an unpacked export, `backup` a phone backup,
`fswalk` a folder to scan; a type that is not one product names its
ways in (email's are `jmap`, `gmail`, `mbox` and `apple_mail`). A table
that reads files carries its own `path`.

A **node** is one thing in your library: a conversation, a message in
it, a page, a photo, a folder. Each has a place in the Library's tree
and is one row of the table `datalib_nodes`, which is what a search
answers from. Some nodes are documents, which open as a page of their
own.

Conventions: exports land under `~/backups/`; adjust to taste and point
the source at them. `latchkey` is the one the Datalib installer put on
your `PATH`. Wherever a command takes a secret, it is written as
`$(pbpaste)`: copy the secret to your clipboard, then run the command,
and your shell history keeps `$(pbpaste)` rather than the secret.

The credentials `latchkey` stores are the same session your browser
has. Anything that can run commands as you can use them to act as you
on that service; read
[who can use your sign-ins](first_time_user.md#who-can-use-your-sign-ins-and-why)
before storing any.

The `latchkey auth` commands here sign in on the machine you run them
on. If `LATCHKEY_GATEWAY` is set in your environment, a latchkey gateway
holds the credentials instead, and those commands may be refused or sign
in somewhere else: sign in, or ask for access, wherever that gateway is
managed. Either way, `datalib-step probe <type>` says whether the
sign-in works; for a type reached more than one way, name the way with
`--method` (`datalib-step probe calendar --method google`).

## Sources

One page per source type, by type:

- `airvisual`: [IQAir AirVisual](sources/airvisual.md)
- `apple_messages`: [Apple Messages](sources/apple_messages.md)
- `apple_photos`: [Apple Photos](sources/apple_photos.md)
- `baby_connect`: [Baby Connect](sources/baby_connect.md)
- `beeper`: [Beeper](sources/beeper.md)
- `calendar`: [Calendars](sources/calendar.md)
- `chatgpt`: [ChatGPT](sources/chatgpt.md)
- `claude`: [Claude](sources/claude.md)
- `claude_code`: [Claude Code](sources/claude_code.md)
- `codex`: [Codex](sources/codex.md)
- `contacts`: [CardDAV, Fastmail, Google and `.vcf` contacts](sources/contacts.md)
- `discord`: [Discord](sources/discord.md)
- `email`: [Gmail, Fastmail, Apple Mail and mbox](sources/email.md)
- `facebook`: [Facebook](sources/facebook.md)
- `file_inventory`: [File inventory](sources/file_inventory.md)
- `garmin`: [Garmin Connect](sources/garmin.md)
- `github`: [GitHub](sources/github.md)
- `gitlab`: [GitLab](sources/gitlab.md)
- `google_chat`: [Google Chat](sources/google_chat.md)
- `google_drive`: [Google Drive](sources/google_drive.md)
- `google_takeout`: [Google Takeout](sources/google_takeout.md)
- `gpx`: [GPS tracks](sources/gpx.md)
- `granola`: [Granola](sources/granola.md)
- `lightroom`: [Lightroom](sources/lightroom.md)
- `linear`: [Linear](sources/linear.md)
- `linkedin`: [LinkedIn](sources/linkedin.md)
- `markdown`: [Markdown](sources/markdown.md)
- `media`: [Media](sources/media.md)
- `notion`: [Notion](sources/notion.md)
- `pdf`: [PDFs](sources/pdf.md)
- `perseus`: [Perseus Digital Library](sources/perseus.md)
- `signal`: [Signal](sources/signal.md)
- `slack`: [Slack](sources/slack.md)
- `sms_backup_restore`: [SMS Backup & Restore](sources/sms_backup_restore.md)
- `todoist`: [Todoist](sources/todoist.md)
- `whatsapp`: [WhatsApp](sources/whatsapp.md)
- `yolink`: [YoLink](sources/yolink.md)
