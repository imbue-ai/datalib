# Audit: which products Latchkey and Datalib can get data out of, 2026-12-08

A dated record, not reference. It was checked on 2026-12-08 against
Latchkey 3.32.0 (Datalib pinned 3.30.1 that day) and Datalib at
`b1b99aaaf`, and against vendors' documentation as it read that day.
APIs, MCP servers and terms change monthly; check a claim against its
`sources` before repeating it as current.

[`source_support.json`](source_support.json) lists 134 products from
79 companies. For each product it lists every way a person can get their
own data out (a public API, an official MCP server, the private
endpoints the vendor's own app calls, an export, the app's local
database, a backup), and for each of those:

- whether upstream can say what changed (`incremental`), so a solid
  incremental sync is possible;
- whether it allows writes (`write_access`);
- who among the product's users can use it (`audience`): anyone, a
  paid plan, businesses only, partners the vendor approved, or people
  in some regions;
- the endpoint it goes through (`service`). Products that share one
  endpoint name the same service, so Microsoft Graph, which serves nine
  products, counts as one thing for Latchkey to add;
- how well Latchkey supports signing in to it (`latchkey.support`), and
  with which service;
- whether a Datalib source reads it (`datalib.support`), and which;
- the risks of relying on it (`thin_ice`): an undocumented API, a
  credential taken from a browser session, Cloudflare, a token that
  cannot be refreshed, a reverse-engineered format, the vendor's terms,
  an announced policy change;
- caveats and the URLs the claims came from.

Companies are sorted by name, products within them by name. The file's
`vocabulary` defines every value a field can take, and marks which risks
count as thin ice. `//tools:source_support_test`
checks the order and that every value is in the vocabulary.

## Viewing it

[`index.html`](index.html) is an AG Grid view with one row per
mechanism. Drag any column header into the bar above the grid to group
by it, or use the buttons to group by company, category, mechanism or
service. The Users column is a bar scaled linearly, so a billion-user
product dwarfs the rest. Four buttons narrow the grid to the questions
the audit was made for:

1. **Latchkey is missing:** a product Latchkey cannot sign in to by any
   of its mechanisms, and each of its live ways in over HTTP that anyone,
   or anyone on a paid plan, could use.
2. **Another way in:** a live way in over HTTP that Latchkey has no
   service for, on a product Latchkey already signs in to some other
   way, such as an MCP server beside a REST API.
3. **Datalib is missing, Latchkey can:** a mechanism Latchkey already
   signs in to that no Datalib source reads.
4. **On thin ice:** a mechanism Latchkey or Datalib relies on today
   that carries a serious risk.

The counts above the grid put every mechanism in exactly one place for
Latchkey and one for Datalib, so each line sums to the total.

The page fetches the JSON beside it, so serve the folder rather than
opening the file:

```sh
python3 -m http.server -d docs/dev/audits/source_support 8765
```

To hand it to someone as one file, bake the JSON into the page, which then
reads the embedded copy instead of fetching it:

```sh
python3 tools/bake_source_support.py support_matrix.html
```

It loads AG Grid Enterprise 36.3.0 from jsDelivr without a licence key,
so the grid shows a trial watermark and logs a licence notice in the
console.

## What it found

**Latchkey is missing** 29 products, through 26 services (34
mechanisms):

- **Microsoft 365, the largest gap by users.** One service, Microsoft
  Graph, covers Outlook mail, calendar and contacts, OneDrive, Word,
  Excel, PowerPoint, OneNote and To Do, and Latchkey has no Microsoft
  service. Exchange Online's EWS is blocked by default from 2026-10-01
  and shut down on 2027-04-01, so Graph is the way in. Teams is not on
  this list: its chats are open only to work accounts.
- **Big consumer services with an API:** X (billed per call), YouTube,
  Spotify (needs Premium), Strava, Oura, Evernote's MCP (paid plans),
  and the Google Photos Picker, which cannot read a whole library.
- **Seven products reachable only by a private web API**, which their
  terms mostly forbid: Facebook, Instagram, LinkedIn, Reddit, Gemini,
  Google Keep and Codex's cloud tasks.
- **Mechanisms Datalib already reads without a Latchkey service:**
  iCloud CalDAV and CardDAV (any DAV server other than Fastmail's needs
  a service registered by hand in a terminal) and YoLink (its secrets
  sit in `config.toml`). Also Beeper's Matrix account, IQAir's device
  and station APIs, and Cursor's Cloud Agents API.

**Missing, but open only to some** (27 mechanisms), so not counted
above: Microsoft's Work IQ MCP and Teams (work accounts), Google's Data
Portability API and LinkedIn's (the EU and a few other regions),
Facebook's and Instagram's Graph APIs (App Review; Instagram only for
business accounts), Reddit's and Evernote's APIs (approval), the
Claude Code and Codex compliance APIs (enterprise plans), Google Keep's
API (Workspace), Lightroom's partner API, and WhatsApp's third-party
agents (some countries; an agent sees only its own chat).

**Another way in** (70 mechanisms on 61 products): mostly official MCP
servers beside a REST or JMAP service Latchkey already has. Google
Workspace's (Gmail, Drive, Docs, Sheets, Slides, Calendar, People;
generally available since 2026-11), Slack's (since 2026-02), Fastmail's
(since 2026-04), and GitHub's, Linear's, Todoist's, Zoom's, Dropbox's,
Stripe's, Sentry's, Calendly's and Figma's; and REST APIs beside an MCP
Latchkey already has, such as Jira's, Confluence's and Trello's.

**Datalib is missing, Latchkey can** (48 mechanisms). These include
Dropbox, Zoom recordings and transcripts, Asana, Airtable, Figma,
Readwise, Otter and Fathom; the Atlassian MCP (Jira and Confluence) and
the Trello MCP; Notion's MCP; and JMAP contacts on Fastmail. Telegram's
entry is a bot token, which never sees a person's own chats.

**Chat networks through a bridge.** Every network Beeper connects (20,
by Beeper's help pages) has a `Beeper` row, and Datalib's `beeper`
source reads 19 of them from the desktop app's cache. iMessage is the
exception: Beeper reads `chat.db` live and caches none of it. Nine of
those networks were added as products for Beeper's sake alone (Google
Messages, Google Chat, Google Voice, GroupMe, LINE, Snapchat, Tumblr,
Viber, WeChat), and their own exports and APIs were not surveyed.
Cloud in a Bottle's self-hosted bridges (Signal, WhatsApp, Messenger,
Instagram) keep each chat in a SQLite store on the person's server and
answer one HTTP API, its messaging service (a v0.1 draft); only the
Signal app's repository was public on 2026-12-08. WhatsApp Web's own
linked-device protocol, which those WhatsApp bridges speak, has a row
of its own: it is not HTTP requests, so Latchkey cannot sign it; a
newly linked device gets only recent history; and WhatsApp's help says
linking an unofficial client can get the account banned.

LinkedIn is under Microsoft, which owns it, with the category "social";
Datalib reads its "Get a copy of your data" export, messages included,
and Beeper bridges its messages.

**On thin ice** (45 mechanisms through 25 services):

- **Every Google REST API Datalib reads.** Google's
  [2026-11 Workspace post](https://workspaceupdates.googleblog.com/2026/11/mcp-servers-cli-standardized-usage-tiers-now-available.html)
  says "AI agents or similar access tools" must use Google's MCP servers
  or the Workspace CLI instead of the REST APIs, with enforcement from
  2027-02-01. Its new AI Tools Addendum restricts storing data derived
  from Workspace APIs for extended periods. The post does not say
  whether consumer accounts, or a personal mirror, are covered.
- **Claude and ChatGPT:** private web endpoints behind Cloudflare, signed
  in with a credential taken from the browser. ChatGPT's token lasts
  about ten days with no refresh.
- **Discord:** reading as the person, which Discord's terms forbid.
- **Slack:** the web client's session token, and two methods only the
  web client calls (`client.counts`, `saved.list`).
- **Garmin:** the Connect app's private API, signed in with a consumer
  key published by `garth`, a library now deprecated after Garmin
  changed its sign-in. Check that the vendored plugin still signs in.
- **Baby Connect and YoLink:** requests worked out from the website and
  the Android app. YoLink keeps only about 66 days of history.
- **Granola:** the MCP's answers are undocumented text, and meeting ids
  changed shape on 2026-12-01.
- **Notion:** Latchkey 3.32.0 calls its `notion` service legacy and
  points to `notion-mcp`.
- **Beeper:** Datalib reads every network Beeper connects (19 of them)
  from the Beeper Desktop app's private cache, and most of Beeper's
  bridges speak the network's private client protocol. Each network has
  its own Beeper row, all naming the one service `Beeper`.
- **Local formats worked out from the app:** Messages' typedstream,
  Photos' Core Data schema, Apple Mail's Envelope Index, the Lightroom
  catalog, Beeper's cache, WhatsApp's crypt15, Signal's backups, and
  Claude Code's and Codex's transcripts.

## How it was made

1. **Latchkey:** `latchkey services list` and `services info` for every
   service, run from Latchkey 3.32.0 with `LATCHKEY_DIRECTORY` pointing
   at an empty folder, plus the three services Datalib's wizard
   registers (`claude-ai`, `chatgpt`, `babyconnect`) and the Garmin
   plugin it vendors (`docs/dev/latchkey.md` §"Three kinds of service").
2. **Datalib:** each provider's `INGEST.md`, its config crate's ingest
   methods, `datalib/ui/src/config/catalog.ts`, and the code where the
   two disagree. Each `datalib.evidence` names the files.
3. **Vendors:** each product's current documentation, read on
   2026-12-08. A mechanism whose `sources` is empty, or whose caveats
   say "not re-checked", rests on earlier knowledge. Userbase figures
   are order-of-magnitude guesses, and `userbase_basis` says what each
   rests on.

To refresh it, repeat those three reads, then edit the JSON and run the
test. The `latchkey` and `datalib_commit` fields at the top say what
was read.
