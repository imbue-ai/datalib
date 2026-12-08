# Containers as nodes: retiring the grid's container columns

*Mirror of the [Containers as nodes](https://claude.ai/artifact/LNj7n8NaKvqwgKLRJMdJ2q) Claude Doc, which is the source of truth while this plan is under review. Edit the doc and re-mirror this file; don't edit it here. Proposal (2026-11-30), revised 2026-12-03; partly built: PRs #2241, #2254 and #2260 are on main, and step 6 is dropped (see Status).*

**Proposal:** each grid row stops carrying copies of its containers in five text columns. A container that exists upstream becomes a node in the Library tree, everything else about a row becomes a searchable term, and one column the index fills from the nodes above a row replaces the five.

## Status, 2026-12-03

**On `main` since PR #2241:** the search half of step 4, and step 7. `channel:`, `subject:` and `datalib_node_id:` find the rows under a node by walking down `parent_uuid`, with no path column (§ The columns go). Channel and DM names drop their `#` or `@`, and Slack's and Notion's threads are named for their first message. `org_name:` became `org:`, the old spelling kept as an alias.

**On `main` since PR #2254:** the rest of step 4. The renders no longer write `account`, `org_uuid`, `org_name`, `project`, `channel`, `conversation_uuid` or `conversation_name`, and the grid index has no such columns. A named thing's name is in `name`, on its own row only, and a row's document is `document_uuid`. `project:`, `org:` and `account:` match nodes of their own kind by name (open question 11). New nodes carry what the columns held: a Claude organization, a Google Takeout product, a Facebook inbox and a Facebook group. The UI shows one column, In, of the names above a row, read up `parent_uuid` when a page of rows is read; it replaces `browsePresets.ts`'s per-source columns. A ChatGPT project has been a node since its render's v19, and Beeper's accounts since PR #2355.

**On `main` since PR #2260:** step 8. A document's front matter says `name:`, not `title:`, and `indexed_markdown` reads a document's name from its grid row's `name`. The renderer version moved from `rust-v2` to `rust-v3`, so every source renders again once; nothing is embedded again, since the search index strips the front matter before it draws a document's text. The grid's Subject column is now Name, the row's own name: its contact, else its people on a conversation's own row, else its own name. The In column ends at the row's document, whose chip opens it on a double-click, and the Document column is gone. The sort menu's "Title A to Z" is "Name A to Z", and a saved sort on `subject_ref` still sorts by Name.

**Dropped (2026-12-04):** step 6. `filings` stays (open question 8). **Not started:** step 3 (Garmin) and step 5 (single-child auto-expand).

What merged since 2026-11-30 and bears on this plan:

| PR | What changed | What it means here |
| --- | --- | --- |
| #2163 | The grid index keeps one table of nodes, `data_nodes`; `nodes` is gone | "The nodes above a row" are `data_nodes` rows. No change to the plan |
| #2174 | Under *Data*, a source's data is a node of its own that opens on its places alone; its steps moved under *Manage › Sources* | The auto-expand rule no longer has steps to skip (§ Accounts) |
| #2190 | `grid_rows.entire_chat` is dropped | One fewer copy of a row's document, by the companion plan's step 8 |
| #2163–#2190 | The companion plan, [Tables that explain themselves](https://claude.ai/artifact/YRFgZgXUPo5RnXQe6Wjrey), is mostly built | It leaves the five columns to this plan, hands it `conversation_uuid` and `conversation_name` (decided in § Documents are nodes), and asks whether a reaction sits under its message (open question 6 here) |

**What this revision changed in the plan:**

1. **Documents are nodes too:** `conversation_uuid` and `conversation_name` go with the five columns (§ Documents are nodes).
2. **Every node has a name:** Slack's and Notion's threads are named for their first message, and a channel's or DM's name drops its `#` or `@`.
3. **One word, Name,** in the four places that call a node's name something else.
4. **The keys match by kind:** `channel:` matches only channel nodes, and `datalib_node_id:` replaces `datalib_document_id:`.
5. **A test of the keys** on TNG, failing today on 17 points.
6. **The diff sources** stay without nodes for now; the companion plan's step 9 covers them.

## Why

Since #2124, #2128 and #2135, `data_nodes` holds each container once. `grid_rows` still copies containers onto every row, as text, in five columns (TNG tables audit, finding 3):

- `account`, `org_uuid`, `org_name`, `project`, `channel`.

Each column means something different in each source. `project` is a repository for GitHub, a product for Google Takeout, a Messenger folder for Facebook, and the backup app's name for SMS Backup & Restore. `channel` is a calendar, an address book, a YoLink sensor or a Garmin activity type. So:

1. **Some values only repeat a node that already exists**, such as a Slack workspace or a GitHub repository.
2. **Some name a real upstream container that has no node**, such as Takeout's products or Facebook's Messenger folders. The Library tree is missing a level a person would expect.
3. **Some are not containers at all**, such as Garmin's activity type or the constant "SMS Backup", but sit in the same columns as the containers.

## The rule: a level only where upstream has one

Datalib does not impose a hierarchy a source does not have. A tree level says that each thing in it belongs there and nowhere else, in an order that is upstream's, not ours. Where two groupings could usefully nest either way round, neither contains the other: they are attributes, searched and filtered on, not levels.

A value becomes a node only when all three hold:

1. **Upstream presents it as something you open**: a folder, a workspace, a channel, an inbox, a device.
2. **Each thing is in exactly one of them.** A thing in several groupings at once is labelled, not nested: an email thread carries each of its labels, and none of them is its parent. A source records that in `filings`; a person's labels are the Annotations applet's (open question 8).
3. **The nesting order is upstream's.** If the order could be swapped and still make sense, it is not containment.

Two levels Datalib already makes pass the test: Slack's *DMs* (#2127), since Slack's own sidebar has a Direct messages section, and a calendar exception under its series (audit finding 8), since an exception belongs to one series.

## Per source: what each value becomes

Every value the five columns hold in the TNG index, measured 2026-11-30. **Copy** means the node exists and the column only repeats it. **New node** means an upstream container that gets a node. **Attribute** means a searchable term on the row. **Drop** means it says nothing a row or node does not already say.

| Source | Column | Values in TNG | Becomes |
| --- | --- | --- | --- |
| Slack | `org_name` | USS Enterprise NCC-1701-D | Copy: the workspace node |
| Discord | `org_name` | USS Enterprise, Starfleet Academy | Copy: the server nodes |
| Claude | `org_name` | USS Enterprise | New node: the org. One source lists every org its login belongs to (`/organizations`), and each conversation is in one |
| Claude | `project` | Bridge Operations, Stellar Cartography | Copy: the project nodes |
| Claude Code, Codex | `project` | enterprise | Copy: the project-folder node |
| GitHub, GitLab | `project` | enterprise-d/replicator-firmware, enterprise-d/holodeck | Copy: the repository node |
| Google Takeout | `project` | Gemini, Google Maps, Google Voice, My Maps, Play Books, YouTube | New node: one per product, as the export's folders are |
| Facebook | `project` | Messenger, Messenger · requests, Messenger · filtered, Messenger · end-to-end encrypted | New node: Facebook's own inbox folders |
| Facebook | `project` | Starfleet Academy Alumni, Ten Forward Regulars, Facebook group | New node: a group, holding its posts. Not "Facebook group": that is the name a post gets when the export does not say its group, with a problem recorded. Such a post goes in no group node |
| Beeper | `project` | T1701D-U0PICARD, tng-picard-account-uuid | Drop: raw ids that repeat `account` |
| SMS Backup & Restore | `project` | SMS Backup (on every row) | Drop: the backup app's name |
| Calendar | `channel` | Bridge, Engineering | Copy: the calendar node |
| Contacts | `channel` | Bridge, Engineering, Borg, Maquis | Copy: the address book and category nodes |
| YoLink | `channel` | stasis_unit_alpha, deck_12_water_main, … | Drop: each sensor's own row (`Sensor Device`), its name copied into `channel`. Whether a sensor becomes a node is open question 9 |
| AirVisual | `channel` | Sickbay, Ten Forward | Drop: each monitor's own row (`Sensor Device`), its name copied into `channel`. Open question 9 |
| Garmin | `channel` | Running, Cycling | Attribute: the activity's type |
| Garmin | `channel` | Forerunner 265 | Drop: the watch's own row (`Garmin Device`), its name copied into `channel`. No activity carries it |
| LinkedIn | `channel` | Connections | Drop: the one list a connection is in |
| Facebook | `channel` | Friends | Drop: the one list a friend is in |
| Email | `account` | picard@enterprise.starfleet | Copy: the account node |
| Beeper | `account` | googlechat, local-signal_ba_TNG, slackgo.T1701D-U0PICARD | Open: a level or an attribute (§ Accounts, open question 5) |
| Claude | `account` | jlpicard@…, an account uuid | Drop: one source is one login. The uuid on 3 rows is that account's own id where its email is unknown (`account_label`), not an org |
| ChatGPT, Discord, Facebook, Google Drive, LinkedIn, Slack | `account` | one each | Drop: the source is the account (§ Accounts) |

The TNG corpus does not hold every value a real library does. Each render's change lists the rule for its source, not only these values.

## Accounts: a level by source type

An account is a level only where one source can hold several accounts upstream. There, account › mailbox is upstream's own nesting, as a mail client shows it. Where a source is one account (a Facebook or Discord export, ChatGPT), the source already is the account, so an account node inside it would be imposed.

The source's type decides this, never how many accounts a library happens to hold. The tree's shape then does not change with the data.

- **An account level:** email. Its Apple Mail mode copies every account Mail holds, each under its own id, so the type can hold several even where a JMAP or Gmail source holds one.
- **No account level:** every source that is one login or one export: Claude, ChatGPT, Discord, Facebook, Google Drive, LinkedIn, Slack.
- **An account level too (PR #2355):** Beeper. Each chat belongs to one bridged account, and each account is a node holding its chats (open question 5).

**In the UI:** a source that can hold several accounts often holds one, and the extra click is annoying. Opening a node whose children are exactly one place also opens that place, and so on down. Since #2174 a source's data node holds only places, so the rule needs no exception for steps. This is UI work in the Library card.

## Attributes: searchable, never a level

A value that fails the test describes the row. It stays searchable as a term on the row, the way a message's labels and mentions already are (`supplied_terms`), not as a column whose meaning changes with the source.

In TNG that is Garmin's activity type (Running, Cycling). A person finds every run with a search, not by opening a folder Garmin does not have. Which search key each attribute answers to is open question 3.

## The columns go

The five columns have three jobs today, and each moves somewhere that does not depend on the source:

| Job today | Where it goes |
| --- | --- |
| The grid shows a row's container (Project, Channel, Account, Org columns) | One column the index fills from the nodes above the row: the path that `library_tree.md` step 7 already plans for `in:<folder>` |
| `project:`, `channel:`, `org_name:`, `account:` find rows | Keys that match, by name, a node of their own kind above the row: a channel for channel:, a project, repository or project folder for project:, a workspace, server or org for org: (org_name: before #2241), an account for account: (open question 11). People typed these searches, so they keep working |
| `browsePresets.ts` picks per source which of the columns to show | The path column, shown for every source |

The renders stop writing the five columns, and the grid index stops storing them. `grid_rows` loses five columns that mean something different in each source and gains one that means the same thing everywhere.

**The search walks the tree; it needs no path.** `channel:bridge` finds the channel nodes named "bridge" through an index on `data_nodes`' names, then the rows under them by walking down `parent_uuid` with a recursive query (`library_tree.md` step 7 has the query and a measurement). Names are stored without Slack's and Discord's #. A name that several channels share finds the rows of all of them: `channel:bridge` finds #bridge in both of TNG's Discord servers. A path column of numbers, as step 7 plans it, would make "everything under a place" one range of an index, about 4× faster for the newest 50 rows under a 300,000-row channel. It waits on a measurement of a large real library.

## Documents are nodes: one name, one id

A document is a node too, so the two columns that copy a row's document onto each of its rows go with the five: `conversation_uuid` and `conversation_name` (decided 2026-12-03). The path column ends at the row's document and answers both.

**Every node has a name.** It is what the tree, the path and the grid show, and what the search keys match. In TNG, three kinds of node lack a good one:

| Node | Its name today | Its name |
| --- | --- | --- |
| A Slack thread (13 in TNG) | its channel's: `#bridge` | its first message's first line, shortened |
| A Notion comment thread (2) | its page's: Bridge Operations Handbook | its first comment's first line, shortened |
| A Slack or Discord channel, a DM | `#bridge`, `@William T. Riker` | `bridge`, `William T. Riker`: the kind says what it is |

`first_line_name` in `datalib_etl_render` names a thread from its first message, and Slack and Notion both call it. Discord's threads already carry upstream's names. A Slack thread's front matter already names it the channel plus its first line (the companion plan's step 3 found the two disagree on 13 of 14 documents), so only the row and the node change. A Google Drive comment thread is named for the first line of the text it was made on, or, when it has no quote, for its first comment (render v13).

**One word: Name.** Four places call a node's name by three words. All four become Name:

| Where | Today | Becomes |
| --- | --- | --- |
| `data_nodes` | `name` | stays |
| The grid's column | Subject (`conversation_name`, chips in `subject_ref`) | Name: the row's own name. The In column shows the names above it, ending at its document, and the Document column goes |
| The grid's sort menu | Title A to Z | Name A to Z |
| A document's front matter, and `indexed_markdown`'s field | `title` | `name` |

A contact's job title and an HTML `title=` tooltip mean something else and keep the word. All four are derived, so the change costs a re-render.

**The search keys.** Each matches nodes by name or id and keeps what is under them:

| Key | Keeps | Today |
| --- | --- | --- |
| `channel:bridge` | every row under a channel node named bridge | rows whose own `channel` text is bridge: no Slack or Discord row has one |
| `subject:"Poker Night"` | a document node of that name and every row in it | rows whose `conversation_name` is that |
| `datalib_node_id:<uuid>` | that node and every row under it | `datalib_document_id:` keeps a document and its rows |
| `at:<uuid>` | what is directly in that node | unchanged |

`datalib_document_id:` and `conversation:` stay as aliases of `datalib_node_id:` and `subject:`: an alias costs one line, and a search a person typed keeps working. The UI's "Keep only" on a Name cell writes `datalib_node_id:`. A message is a node like any other, and its reactions sit under it (PR #2359), so a message's id finds the message and its reactions.

**The test.** `search_keys.rs`, beside `container_answers.rs` in the grid index's tests, names TNG rows each key must find and rows it must not, by their source's own id. On branch `claude/datalib-2119-approach-d0agt7` (f70cb3ac) it fails on 17 points:

- `channel:bridge` finds no Slack or Discord row (9);
- `channel:Bridge` finds a calendar's events and an address book's cards (2);
- Slack's and Notion's threads are not named for their first message (4);
- `datalib_node_id:` is not a key (2).

It passes on main since PR #2241 built the search half of step 4, and step 7.

**The diff sources.** `slack-diff` and `tng_contacts-diff` emit no nodes, so their 18 rows have no path. Diffs are little used, and that is accepted for now (2026-12-03). The companion plan's step 9 has a diff emit the tree of what it compares, pruned to the differences.

## Order of work

Each step is one PR and useful alone. None migrates a raw store: each costs a re-render of the sources it touches, and step 4 a rebuild of the grid index.

1. **This plan, reviewed**, with the open questions below answered.
2. **New nodes**, one PR per source or a few at a time: Takeout's products, Facebook's Messenger folders and groups, and Claude's orgs. Beeper's accounts followed in PR #2355. Each is emitted once (`RenderCtx::emit_containers`), and its rows point at it. The Library tree goldens show the new levels.
3. **Attributes become terms**: Garmin's activity type. Independent of step 2.
4. **The columns go**: renders stop writing them, the index drops them, `project:`, `org:` and `account:` match nodes by name and kind, and the UI shows the names above a row in one column. The two document columns go in the same step. Its search half is on `main` since #2241, the rest since #2254. Each row's page read returns every node above it with its name, kind and search key, so a later change can show a column per key (Channel, Project, Org, Account) in a table again without the index changing. Sorting and grouping by those columns on the server is not built.
5. **Single-child auto-expand** in the Library card. UI only, any time; the other agent's area.
6. **Dropped (2026-12-04): `filings` stays.** This step was to replace `filings` with the Annotations applet's labels. Five renders write `filings`: email (a thread's labels), Google Drive and PDF (a file in several folders), Lightroom (keywords and collections) and contacts (a group's members). A label filing can say everything a `filings` row says, but the two live in different stores, read at different times, so one shape would not remove a code path. Open question 8 has the reasons.
7. **Every node has a good name**, built in #2241: Slack's and Notion's threads are named for their first message through `first_line_name` in `datalib_etl_render`, and channel and DM names drop their `#` or `@`. A Google Drive comment thread is named for the first line of the text it was made on, or, when it has no quote, for its first comment.
8. **One word, Name:** the grid's column and sort menu, the front matter's key and `indexed_markdown`'s field (§ Documents are nodes). The In column ends at the row's document, and the Document column goes. A re-render of every source; on `main` since #2260.

## Open questions

- [x] **1. Remove the columns outright?** Leaning yes (Thad, 2026-11-30): this plan removes them once the path column lands. The other way is to keep them as copies the index fills from the nodes: less work, but five columns that each mean something different per source stay. Answered: yes, #2254 removed them.
- [x] **2. Claude's org and account.** Answered 2026-12-01: one source lists every org its login belongs to (`claude/INGEST.md`, `/organizations`), so the org is a node. One source is one login, so the account is no level. The uuid in `account` on 3 TNG rows is that account's own id where its email is unknown, not an org's.
- [ ] **3. Which search key does an attribute answer to?** For example `type:running` for Garmin, or a key named for each attribute.
- [x] **4. Facebook's "Facebook group".** Answered 2026-12-01: it is the name a post gets when the export does not say its group, and the render records a problem for it (`facebook_render/src/posts.rs`). As a node it would put unrelated groups' posts in one place, so such a post goes in no group node.
- [x] **5. Are Beeper's accounts a level?** Each chat belongs to one bridged account. If Beeper's app shows one inbox across accounts with the account as a filter, the account is an attribute. Answered: yes, each account is a node holding its chats (PR #2355).
- [x] **6. Does a reaction's row sit under its message?** The companion plan's open question 3. Today it sits under the document, and the message is named only inside `upstream_id`. Upstream shows a reaction on its message, and each reaction is on one message, so it passes this plan's test. Answered: yes, a reaction sits under its message (PR #2359); one whose message the mirror does not hold stays under the document.
- [x] **7. `org_uuid` in the UI.** Answered 2026-12-01: only the Org cell's tooltip reads it (`GridCard.ce.vue`). It goes with the column in step 4.
- [x] **8. One shape for a label, two writers.** Answered 2026-12-04: `filings` stays, and step 6 is dropped. A source's label (a Gmail label, a Lightroom keyword) is upstream's and its render rebuilds it; a person's is kept in `datalib_curated/` and read live by search, so annotating re-indexes nothing. The search already has one reader for both: `label:` matches the terms a render writes and the terms the Annotations applet's filings give, by the same rules. A shared row shape would not merge the paths: a source's filings are written per document (`owner_uuid`) into its render store and the grid index, a person's into the curated store, and each is read where it is. Merging those means the index takes a second writer or a source's filings leave the index, neither worth it. A file in two Drive folders is also not labelled: upstream puts it in both.
- [x] **9. Is a sensor, or a Garmin device, a node?** Added 2026-12-02. Each is already a row (`Sensor Device`, `Garmin Device`) inside its source's one document, and the YoLink and AirVisual apps list devices, so it passes the test. But its readings are in the time-series store, not grid rows, so a node would hold no rows: opening it would have to show its chart. Answered (2026-12-04): not in this plan; the `channel` copy is dropped either way.
- [x] **10. The diff sources.** Answered 2026-12-03: they stay without nodes for now, since diffs are little used. The companion plan's step 9 has a diff emit the tree of what it compares, pruned to the differences.
- [x] **11. Do `project:`, `org_name:` and `account:` match only nodes of their own kind, as `channel:` does?** Answered 2026-12-03, yes: `project:` a project, repository or project folder; `org_name:` a workspace, server or org; `account:` an account node. Otherwise `channel:Bridge` and `project:Bridge` find the same rows, and the keys say nothing. Deferred in #2241, built on the branch since: the keys match nodes, and a source that has no node of a kind is not found by its key.
