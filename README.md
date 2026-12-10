# Datalib ✊

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/mission-dark.png">
  <img src="docs/assets/mission-light.png" width="480" alt="Organize the world's (struck out) your own information and make it universally (struck out) accessible and useful to you, your way.">
</picture>

Datalib is about ***personal data sovereignty***. It liberates your data from silos and helps you run powerful AI tools on it, locally, on your own terms.

> [!NOTE]
> **Datalib is beta.** An upgrade may still change how your data is
> stored on disk, but it brings your existing library along: it
> converts what each source downloaded to the new format, and at most
> rebuilds the documents and the search index from that, which can take
> a while on a large library. We aim never to ask you to re-download a
> source.

Datalib mirrors your personal data — chats, email, messages, contacts,
documents, photos, health and fitness — out of the services that hold it and into one place
you own: a folder on your own computer, in open formats, with history.
Once it is there you can search it, join it across sources, and point
whatever tools you like at it, without asking anyone's permission.

Think of it as the data warehouse and pipelines a big company runs over
its own data, in laptop-sized packaging. Hat tips to
[Perkeep](https://perkeep.org/) and
[Dogsheep](https://dogsheep.github.io/), which got there first.

Datalib is an early Imbue project. It is read-only today: it brings
data in and never writes anything back to a source.

## What it's for

- **Gather, organize, search and annotate all your data in one place.**
  Your mail, chats, documents and photos from every service come into
  one folder on your computer. One search box reads every source at
  once, by words or by meaning
  ([Searching your mirror](docs/user/searching.md)). You can organize
  and annotate data of any kind, whether a message, a document, a
  photo, a contact or another annotation: add labels, stars and
  comments, and file it into folders of your own
  ([the Annotations app](docs/user/annotations_app.md)).
- **An LLM Wiki over all your data.** Andrej Karpathy's
  [LLM Wiki](https://gist.github.com/karpathy/442a6bf555914893e9891c11519de94f)
  has an AI agent read a set of raw sources it never changes, and write
  and keep up a set of linked Markdown pages about them, so that what
  it learns builds up instead of being worked out again for every
  question. Datalib is a more advanced base for one:
  1. **The sources are everything you have**, not a hand-picked set of
     articles: mail, chats, documents, photos, health data. Datalib
     keeps them up to date and never writes to the services they came
     from, and every sync is kept in each store's history.
  2. **Search keeps working as the library grows.** Karpathy's index
     file works up to about a hundred sources, and past that he
     suggests a search tool. Datalib's search reads every source by
     words and by meaning, and an agent can run it from the command
     line and get JSON back, or query the stores with SQL
     ([Agent user guide](docs/agent_user.md)).
  3. **A page can cite exactly what it is about.** Every message,
     document, photo and contact has a `datalib:` link that survives
     edits to it, so a page can point at the email it summarizes.
  4. **You review what the agent writes.** An agent's labels, ratings
     and comments wait for you to accept or refuse them, and every
     change is a commit you can undo. The wiki itself, kept as a folder
     of Markdown, can be a source of its own, searched beside
     everything else.

  Datalib does not run the agent; you point your own at it. Read
  [the warnings below](#read-this-before-you-point-an-agent-at-it)
  before you do.
- **Offline backup, and a way out in an emergency.** *Plan your cloud
  exit strategy before you need it.* If an account is locked, a service
  shuts down or is sold, or a phone is lost, your copy is still a folder
  on your own disk. You can read it with no network, and get it out as
  Markdown or SQLite ([Getting your data out again](#getting-your-data-out-again)).
  A source can keep its copy of what you delete upstream, so you can
  clear your history from a service and still have it here
  ([Keeping what you deleted upstream](docs/dev/deleted_upstream.md)).
  Datalib recovers what you can *read*: it cannot put the data back
  into the service, and while it is beta it should sit beside your
  other backups, not replace them.
- **Building your own apps across sources.** An app can read your mail,
  chat and calendar from the local mirror instead of calling each
  service itself, and join them as it likes
  ([Building an app on Datalib](docs/user/building_on_datalib.md)).
- **Tracking your health and fitness over time.** Garmin's daily
  metrics (sleep, heart rate, stress, Body Battery, HRV, steps), your
  weigh-ins and each activity's heart rate and speed are kept as
  charts and as time series you can query, next to everything else in
  your library ([Time series](docs/dev/time_series.md)).
- **Viewing data that has no good viewer of its own.** A Facebook or
  Google Takeout export is a folder of JSON files, a Signal or WhatsApp
  backup is an encrypted file only the phone app reads, and a Garmin
  activity is a binary FIT file. Datalib renders each as pages you can
  read, browse and search: conversations as chats, an activity as a
  page with its heart rate and speed charted.
- **Organizing historical documents and media for research.** PDFs,
  photo libraries (Apple Photos, Lightroom) and Markdown notes become
  searchable next to the mail and messages about them, and photos can
  be searched by what is in them. Labels and folders let you arrange
  them as the research needs.
- **Handing down your digital legacy.** A library is one folder, and
  the Markdown export is plain text that any editor will open decades
  from now. Much of what is in it was written by other people, so
  decide what to pass on with that in mind.

## Get started

Three ways in, from least to most hands-on:

1. **The desktop app** (macOS, Apple Silicon).
   [**Download the `.dmg`**](https://github.com/imbue-ai/datalib/releases/latest/download/Datalib-aarch64-apple-darwin.dmg)
   of the latest release. It asks which folder to keep your data in,
   then opens the app; you add your first source with **Add source** on
   the **Manage** tab.
2. **The command-line tools** (macOS or Linux). One line installs them:

   ```sh
   curl -LsSf https://raw.githubusercontent.com/imbue-ai/datalib/main/scripts/install.sh | sh
   ```

   It picks the build for your machine, checks its hash, and links the
   tools into `~/.local/bin`. The
   [**first-time user guide**](docs/user/first_time_user.md) walks
   through the install's options, credentials, the config file, and
   your first sync.
3. **Hand it to your agent.** Point an AI coding agent at this
   repository and ask it to set you up.
   [`docs/agent_user.md`](docs/agent_user.md) is written for an agent
   running Datalib on your behalf, and once the tools are installed
   `datalib-step help` prints it and every doc it links to, no checkout
   needed; [`AGENTS.md`](AGENTS.md) is for one working on the code.

Just looking? Every release publishes a
[**sample library**](docs/user/sample_library.md),
[`star_trek_tng_demo_library.zip`](https://github.com/imbue-ai/datalib/releases/latest/download/star_trek_tng_demo_library.zip): made-up data from the world of *Star
Trek: The Next Generation* across 27 sources, already synced. Unzip it
and open the folder in the app to try search, the documents, contacts
and annotations without handing Datalib anything of yours; syncing it
reaches nothing outside the folder.

The sample library also shows that a library is nothing but its files.
A release's build machine syncs it and zips the folder; you unzip it on
another computer, at whatever path you like, and it opens with nothing
to rebuild. Backing up, moving and restoring your own library is the
same copy, made while the app is quit
([Backing up a library](docs/user/backing_up.md)).

Cautious? The [Docker image](docs/user/docker.md) keeps the binaries
and your credentials inside a container that sees only the folders
you mount, and it comes with a demo library already loaded, so you can
look before you hand it anything of yours.

## Read this before you point an agent at it

Datalib is Plain Old Software. Running a sync invokes no cloud AI model and no
agent, and sends no telemetry: the only network traffic is Datalib reading
from the services you configured, which means sending them your sign-in and
your requests, plus one-time downloads the first time they are needed: the
search model, its CUDA module on a Linux machine with an NVIDIA GPU, and (for
the command-line install) the Node runtime that latchkey runs on. A sign-in
that opens a browser also loads that service's pages, and may first download
the browser. A package you add is fetched from the URL you gave it, and runs
as you. The Places map draws OpenStreetMap under your data, so opening it
fetches the map tiles for the area you look at from tile.openstreetmap.org,
which learns that area and your address; its **OpenStreetMap** switch turns
that off for the library, and the map then draws the outlines it carries. The one exception is opt-in: a source you set to embed on Modal sends
its text to your own Modal account, to be embedded there
([what leaves the machine for Modal](docs/dev/security_posture.md#what-leaves-the-machine-for-modal)).

What it produces, though, is a very valuable pile of private data in one
place — and most of it was written by other people. Three things follow:

- **Credentials.** Web sources authenticate through
  [latchkey](https://github.com/imbue-ai/latchkey), which keeps live
  session cookies and API tokens on your machine. Any process that can
  run commands as you can use them to act as you on those services, with
  no further prompt. Only do this on a machine you trust. macOS can lock
  a secret so only one signed app reads it, but Datalib doesn't do that
  yet, and such a lock is weaker than it sounds:
  [who can use your sign-ins, and why](docs/user/first_time_user.md#who-can-use-your-sign-ins-and-why).
- **Agents.** Before you let an agent loose on the mirror, read about the
  [lethal trifecta](https://simonwillison.net/2025/Jun/16/the-lethal-trifecta/).
  Treat everything in your mirror as both *private* and *untrusted*
  content. And remember that an agentic harness sends what it reads to a
  model provider: ask yourself whether the people who wrote you those
  messages would be fine with that.
- **Terms of service.** The Claude.ai, ChatGPT and Garmin sources talk
  to the same undocumented APIs those services' own apps use, signed in
  as you.
  It is your data, but check the terms of the services you use, and know
  that those APIs can change without notice.

## Supported data sources

Every source links to its section of [**Getting your data**](docs/user/getting_your_data.md):
what it mirrors, and how to get at yours — a login kept by latchkey, an
export, or a backup pulled off a phone.

### Top tier

The sources we rely on ourselves, and the ones we keep working first.

#### Connected accounts

<table>
  <tr>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#calendar-caldav"><img src="datalib/ui/src/assets/calendar.svg" width="40" height="40" alt=""><br><b>Calendar (CalDAV)</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#chatgpt"><img src="datalib/ui/src/assets/chatgpt.svg" width="40" height="40" alt=""><br><b>ChatGPT</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#claude"><img src="datalib/ui/src/assets/claude.svg" width="40" height="40" alt=""><br><b>Claude</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#contacts-carddav"><img src="datalib/ui/src/assets/contacts.svg" width="40" height="40" alt=""><br><b>Contacts (CardDAV)</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#email-mbox-or-jmap"><img src="datalib/ui/src/assets/email.svg" width="40" height="40" alt=""><br><b>Email (mbox or JMAP)</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#fastmail"><img src="datalib/ui/src/assets/fastmail.svg" width="40" height="40" alt=""><br><b>Fastmail</b></a></td>
  </tr>
  <tr>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#fastmail-calendar"><img src="datalib/ui/src/assets/fastmail_calendar.svg" width="40" height="40" alt=""><br><b>Fastmail Calendar</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#fastmail-contacts"><img src="datalib/ui/src/assets/fastmail_contacts.svg" width="40" height="40" alt=""><br><b>Fastmail Contacts</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#gmail"><img src="datalib/ui/src/assets/gmail.svg" width="40" height="40" alt=""><br><b>Gmail</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#google-calendar"><img src="datalib/ui/src/assets/google_calendar.svg" width="40" height="40" alt=""><br><b>Google Calendar</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#google-chat"><img src="datalib/ui/src/assets/google_chat.svg" width="40" height="40" alt=""><br><b>Google Chat</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#google-contacts"><img src="datalib/ui/src/assets/google_contacts.svg" width="40" height="40" alt=""><br><b>Google Contacts</b></a></td>
  </tr>
  <tr>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#google-drive"><img src="datalib/ui/src/assets/google_drive.svg" width="40" height="40" alt=""><br><b>Google Drive</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#linear"><img src="datalib/ui/src/assets/linear.svg" width="40" height="40" alt=""><br><b>Linear</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#notion"><img src="datalib/ui/src/assets/notion.svg" width="40" height="40" alt=""><br><b>Notion</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#slack"><img src="datalib/ui/src/assets/slack.svg" width="40" height="40" alt=""><br><b>Slack</b></a></td>
  </tr>
</table>

#### On this computer

<table>
  <tr>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#claude-code-local"><img src="datalib/ui/src/assets/claude_code.svg" width="40" height="40" alt=""><br><b>Claude Code (Local)</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#codex-local"><img src="datalib/ui/src/assets/codex.svg" width="40" height="40" alt=""><br><b>Codex (Local)</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#markdown-local"><img src="datalib/ui/src/assets/markdown.svg" width="40" height="40" alt=""><br><b>Markdown (Local)</b></a></td>
  </tr>
</table>

### Best effort / community supported

These work, but few of us run them on our own data, so a change on the service's
side can go unnoticed until someone who does reports it. Reports and fixes are
welcome.

#### Connected accounts

<table>
  <tr>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#baby-connect"><img src="datalib/ui/src/assets/baby_connect.svg" width="40" height="40" alt=""><br><b>Baby Connect</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#calendly"><img src="datalib/ui/src/assets/calendar.svg" width="40" height="40" alt=""><br><b>Calendly</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#discord"><img src="datalib/ui/src/assets/discord.svg" width="40" height="40" alt=""><br><b>Discord</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#garmin"><img src="datalib/ui/src/assets/garmin.svg" width="40" height="40" alt=""><br><b>Garmin</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#github"><img src="datalib/ui/src/assets/github.svg" width="40" height="40" alt=""><br><b>GitHub</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#gitlab"><img src="datalib/ui/src/assets/gitlab.svg" width="40" height="40" alt=""><br><b>GitLab</b></a></td>
  </tr>
  <tr>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#granola"><img src="datalib/ui/src/assets/granola.svg" width="40" height="40" alt=""><br><b>Granola</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#todoist"><img src="datalib/ui/src/assets/todoist.svg" width="40" height="40" alt=""><br><b>Todoist</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#yolink"><img src="datalib/ui/src/assets/yolink.png" width="40" height="40" alt=""><br><b>YoLink</b></a></td>
  </tr>
</table>

#### Exports & backups

<table>
  <tr>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#facebook"><img src="datalib/ui/src/assets/facebook.svg" width="40" height="40" alt=""><br><b>Facebook</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#google-chat-takeout"><img src="datalib/ui/src/assets/google_chat.svg" width="40" height="40" alt=""><br><b>Google Chat (Takeout)</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#google-takeout"><img src="datalib/ui/src/assets/google_takeout.svg" width="40" height="40" alt=""><br><b>Google Takeout</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#google-voice-takeout"><img src="docs/assets/google_voice.png" width="40" height="40" alt=""><br><b>Google Voice (Takeout)</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#linkedin"><img src="datalib/ui/src/assets/linkedin.svg" width="40" height="40" alt=""><br><b>LinkedIn</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#signal-backups"><img src="datalib/ui/src/assets/signal.svg" width="40" height="40" alt=""><br><b>Signal backups</b></a></td>
  </tr>
  <tr>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#sms-backup-and-restore"><img src="datalib/ui/src/assets/sms.svg" width="40" height="40" alt=""><br><b>SMS Backup &amp; Restore</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#whatsapp-backups"><img src="datalib/ui/src/assets/whatsapp.svg" width="40" height="40" alt=""><br><b>WhatsApp backups</b></a></td>
  </tr>
</table>

#### On this computer

<table>
  <tr>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#apple-mail-local"><img src="datalib/ui/src/assets/apple_mail.svg" width="40" height="40" alt=""><br><b>Apple Mail (Local)</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#apple-messages-local"><img src="datalib/ui/src/assets/apple_messages.svg" width="40" height="40" alt=""><br><b>Apple Messages (Local)</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#apple-photos-local"><img src="datalib/ui/src/assets/apple_photos.svg" width="40" height="40" alt=""><br><b>Apple Photos (Local)</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#beeper-local"><img src="datalib/ui/src/assets/beeper.png" width="40" height="40" alt=""><br><b>Beeper (Local)</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#file-inventory-local"><img src="datalib/ui/src/assets/file_inventory.svg" width="40" height="40" alt=""><br><b>File inventory (Local)</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#iqair-airvisual-local"><img src="datalib/ui/src/assets/airvisual.svg" width="40" height="40" alt=""><br><b>IQAir AirVisual (Local)</b></a></td>
  </tr>
  <tr>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#lightroom-local"><img src="datalib/ui/src/assets/lightroom.svg" width="40" height="40" alt=""><br><b>Lightroom (Local)</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#media-local"><img src="datalib/ui/src/assets/media.svg" width="40" height="40" alt=""><br><b>Media (Local)</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#pdfs-local"><img src="datalib/ui/src/assets/pdf.svg" width="40" height="40" alt=""><br><b>PDFs (Local)</b></a></td>
    <td align="center" width="16%"><a href="docs/user/getting_your_data.md#perseus-digital-library"><img src="datalib/ui/src/assets/perseus.svg" width="40" height="40" alt=""><br><b>Perseus Digital Library</b></a></td>
  </tr>
</table>

A source's `type` says *what* is being mirrored (`claude`, `whatsapp`,
…). Its ingest step says *how*, with one table named for the method:
`[steps.params.api]` reads the product's own API, `[steps.params.export]`
an unpacked export, `[steps.params.backup]` a phone backup,
`[steps.params.fswalk]` a folder on disk, and so on (`jmap`, `mbox`,
`caldav`, …). So a `claude` source pulled
from the API and one read from an export share a type and differ only
in that table. Every shape, fully commented, is in
[`all_sources.toml`](docs/user/config_examples/all_sources.toml).
Something not here? Any program that speaks the
[step protocol](docs/dev/step_protocol.md) is a source.

## How it works

Two layers.

**The lower layer is a small, unopinionated pipeline runner.** A data
store is a file in a folder. A data processor is a program, in whatever
language you like. `datalib-pipeline` arranges those programs into a graph
(a DAG), runs it, and re-runs only the steps whose inputs changed. Any
executable that speaks a small NDJSON protocol can be a step — see
[`docs/dev/step_protocol.md`](docs/dev/step_protocol.md).

**The upper layer is the batteries.** Each source above comes with
ready-made steps:

- `ingest` brings the raw data in.
- `render_markdown` turns the raw records into readable markdown (most
  sources have one).
- `embed` adds semantic search, which matches on meaning rather than
  words. Its embedding model runs on your own machine, unless you
  choose to run it on your own Modal account. It is slow, so you can
  turn it off per source.

Across all the sources, `unified_grid_and_search_index` builds one SQL table of every
message and document (`datalib_nodes`) and puts their words in a keyword
search index beside it, and a single search box reads both. A local web UI, also shipped as a desktop
app (Tauri), manages your sources and syncs, searches, and browses the
results.

**The stores are [doltlite](https://github.com/dolthub/doltlite)**:
SQLite's engine over a versioned, content-addressed file format, so a
database file is also a git-shaped history of itself. Every sync is a
commit. That is what makes the pipeline incremental — each stage asks
"what changed since the commit I last read?" rather than rescanning —
and it is what keeps the record of what a source changed or deleted
between syncs.

**Deltas are things too.** If you can render a collection of things,
consider rendering the *difference* between two versions of that
collection — what was added, what was removed, what changed and how.
Code has had this for fifty years; almost nothing else does, and most of
the questions people bring to their own data are questions about change.
Two mechanisms carry it here:

- **Every store keeps its history.** A raw store's commits are the
  syncs; a render store's commits are the renders. `datalib-doltlite`
  reads either at any commit or diffs any two (`dolt_log`, `dolt_diff`),
  and a source's commit history in the app shows what each commit did
  to each table.
- **A comparison is a source of its own.** "Compare two versions…" on a
  source makes a *diff group*: the source's own renderer run at both
  commits and subtracted, written as an ordinary source. Its documents
  carry the changes marked — added and removed sections on green and
  red, edited words inside a modified one — and its grid rows say
  `added`, `removed` or `modified` and which columns moved, so
  everything that works on a source works on the difference.

## What we are aiming for

Near term, we want to be able to ingest and understand many data sources:

- **Big tent** — popular and unpopular sources alike, discovering each
  one's schema rather than forcing it into ours.
- **Local-first** — file-based storage; views and processing work
  offline.
- **Portable** — a library is one folder, so copying the folder backs
  it up, moves it to another machine, or restores it. Every release's
  sample library is such a copy, made on the build machine and opened
  on yours.
- **Incremental** — cheap to keep up to date.
- **Stable identity** — a message keeps its id through content edits, so
  links to it survive.
- **Versioned** — notice when the upstream loses or edits data. The
  history is in the stores, and a diff group renders what changed
  between two syncs as a source of its own.
- **Legible** — render raw data from many schemas into markdown.
- **Findable** — search by metadata, keywords, and vectors.
- **Read-only (for now)** — ingest-only views of every source.

Longer term: all your data in one place instead of one app per data
type; your own apps that join data across sources; as much of your data
as possible in your own hands, in formats you can use; and publishing it
back into other apps.

## Getting your data out again

A mirror you can't leave is just another silo, so the exits are plain:

- **Markdown** — `datalib-step markdown <data_root> --out <folder>`
  writes every conversation or document as an ordinary `.md` file, one
  each, from the render stores that keep them.
- **Search** — `datalib-applet search <data_root> '<query>'` answers as
  the app's search box does, as JSON, with no server: for scripts and
  agents.
- **SQL** — the grid's table, `unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite`,
  is plain SQLite. Each source's own stores are doltlite:
  `datalib-doltlite` ships with the tools and is a `sqlite3` shell that
  understands the versioned format, and one pipe writes a plain SQLite
  file for any tool that wants one:

  ```sh
  datalib-doltlite -readonly slack/ingest/entities.doltlite_db .dump | sqlite3 slack.sqlite
  ```

  From Python, `uv add imbue-datalib-reader` reads a store directly
  ([Reading the raw stores](docs/user/raw_stores.md)).

What an export carries and what it leaves behind, and the GUIs that open
a store, are in the first-time user guide's
[Getting your data back out](docs/user/first_time_user.md#8-getting-your-data-back-out);
the commit history and per-sync diffs in
[`docs/dev/doltlite.md`](docs/dev/doltlite.md).

## Documentation

- [**First-time user guide**](docs/user/first_time_user.md) — install
  the CLI and mirror your own data.
- [**Sample library**](docs/user/sample_library.md) — made-up data to
  try the app on, published with every release.
- [**Getting your data**](docs/user/getting_your_data.md) — per-source
  credentials and exports.
- [**Backing up a library**](docs/user/backing_up.md) — what to copy,
  and what a sync rebuilds.
- [**Running in Docker**](docs/user/docker.md) — the sandboxed way in:
  the demo, your own exports, credentials in the container.
- [**Agent user guide**](docs/agent_user.md) — for AI agents operating
  Datalib on a user's behalf: config, sync, querying, custom steps.
- [**First-time dev guide**](docs/dev/first_time_dev.md) — build and
  hack on Datalib from source.
- [**Contributor runbook**](AGENTS.md) — for humans and AI agents
  working *on* Datalib: the doc map, repo layout, testing rules, and
  conventions.

## License

[MIT](LICENSE). A release carries the notices of the third-party
software it bundles under `licenses/` (in the `.app`,
`Contents/Resources/licenses/`).
