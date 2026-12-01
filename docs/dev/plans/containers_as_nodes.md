# Containers as nodes: retiring the grid's container columns

*Mirror of the [Containers as nodes](https://claude.ai/artifact/LNj7n8NaKvqwgKLRJMdJ2q) Claude Doc, which is the source of truth while this plan is under review. Edit the doc and re-mirror this file; don't edit it here. Proposal (2026-11-30), revised 2026-12-01; nothing of it is built yet (see Status).*

**Proposal:** each grid row stops carrying copies of its containers in five text columns. A container that exists upstream becomes a node in the Library tree, everything else about a row becomes a searchable term, and one column the index fills from the nodes above a row replaces the five.

## Status, 2026-12-01

**Nothing in this plan is built yet.** On `main` at `cd17182b`, the renders still write all five columns, and none of the new container nodes exists. The path column that step 4 waits for is still a plan (`library_tree.md` step 7, `annotations.md` step 5).

What merged since 2026-11-30 and bears on this plan:

| PR | What changed | What it means here |
| --- | --- | --- |
| #2163 | The grid index keeps one table of nodes, `data_nodes`; `nodes` is gone | "The nodes above a row" are `data_nodes` rows. No change to the plan |
| #2174 | Under *Data*, a source's data is a node of its own that opens on its places alone; its steps moved under *Manage › Sources* | The auto-expand rule no longer has steps to skip (§ Accounts) |
| #2190 | `grid_rows.entire_chat` is dropped | One fewer copy of a row's document, by the companion plan's step 8 |
| #2163–#2190 | The companion plan, [Tables that explain themselves](https://claude.ai/artifact/YRFgZgXUPo5RnXQe6Wjrey), is mostly built | It leaves the five columns to this plan, hands it `conversation_uuid` and `conversation_name` (the suggestion waiting in § The columns go), and asks whether a reaction sits under its message (open question 6 here) |

**What this revision changed in the plan:**

1. **Claude:** its org becomes a node, and its `account` is dropped (§ Per source, § Accounts). A source lists every org its login belongs to; it is one login.
2. **Facebook's "Facebook group"** is a fallback name, not a group, and gets no node.
3. **The path column holds numbers, not names**, so step 4 now says how the grid shows a row's place and how `channel:bridge` still finds it.
4. **Auto-expand** is simpler since #2174.
5. **Email's account level** is justified by its source type: the Apple Mail mode copies every account Mail holds.
6. **New open questions:** whether Beeper's accounts are a level at all, and whether a reaction sits under its message.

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
2. **Each thing is in exactly one of them.** A thing in several groupings at once is labelled, not nested: an email thread carries each of its labels, and none of them is its parent. Today a source records that in `filings`; the Annotations applet's labels are to replace it (step 6, open question 8).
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
| YoLink | `channel` | stasis_unit_alpha, deck_12_water_main, … | New node: a sensor, holding its readings |
| AirVisual | `channel` | Sickbay, Ten Forward | New node: a monitor, holding its readings |
| Garmin | `channel` | Running, Cycling | Attribute: the activity's type |
| Garmin | `channel` | Forerunner 265 | Attribute: the watch that recorded it |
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
- **Not decided:** Beeper. Each chat belongs to one bridged account, but Beeper's app may show one inbox across them, with the account as a filter. If so, the account fails the test's first question and is an attribute (open question 5).

**In the UI:** a source that can hold several accounts often holds one, and the extra click is annoying. Opening a node whose children are exactly one place also opens that place, and so on down. Since #2174 a source's data node holds only places, so the rule needs no exception for steps. This is UI work in the Library card.

## Attributes: searchable, never a level

A value that fails the test describes the row. It stays searchable as a term on the row, the way a message's labels and mentions already are (`supplied_terms`), not as a column whose meaning changes with the source.

In TNG that is Garmin's activity type (Running, Cycling) and the watch that recorded an activity (Forerunner 265). A person finds every run with a search, not by opening a folder Garmin does not have. Which search key each attribute answers to is open question 3.

## The columns go

The five columns have three jobs today, and each moves somewhere that does not depend on the source:

| Job today | Where it goes |
| --- | --- |
| The grid shows a row's container (Project, Channel, Account, Org columns) | One column the index fills from the nodes above the row: the path that `library_tree.md` step 7 already plans for `in:<folder>` |
| `project:`, `channel:`, `org_name:`, `account:` find rows | Aliases that match the name of any node above the row. People typed these searches, so they keep working |
| `browsePresets.ts` picks per source which of the columns to show | The path column, shown for every source |

The renders stop writing the five columns, and the grid index stops storing them. `grid_rows` loses five columns that mean something different in each source and gains one that means the same thing everywhere.

**The path column holds numbers, not names.** As `library_tree.md` step 7 now plans it, each segment is a short base62 number the index gives a node once, so "everything under a place" is one range of an index. That decides two things this plan had left vague:

1. **What the grid shows:** the names of the nodes along the path, read from `data_nodes` by those numbers when a page of rows is drawn. The path itself is never shown.
2. **How `channel:bridge` finds rows:** the search finds the nodes named "bridge" in `data_nodes`, then reads the rows under each node's path, as `in:<folder>` reads under a folder. So `data_nodes` needs an index on its names. A name that several nodes share (two channels called #general in two workspaces) finds the rows of all of them, as `channel:general` does today.

## Order of work

Each step is one PR and useful alone. None migrates a raw store: each costs a re-render of the sources it touches, and step 4 a rebuild of the grid index.

1. **This plan, reviewed**, with the open questions below answered.
2. **New nodes**, one PR per source or a few at a time: Takeout's products, Facebook's Messenger folders and groups, YoLink's sensors, AirVisual's monitors, and Claude's orgs. Beeper's accounts wait for open question 5. Each is emitted once (`RenderCtx::emit_containers`), and its rows point at it. The Library tree goldens show the new levels.
3. **Attributes become terms**: Garmin's activity type and watch. Independent of step 2.
4. **The columns go**, once the path column (`library_tree.md` step 7, the other agent's) lands: renders stop writing them, the index drops them, the search keys become aliases, and the UI shows the path column.
5. **Single-child auto-expand** in the Library card. UI only, any time; the other agent's area.
6. **`filings` goes, replaced by labels** once the Annotations applet keeps labels (`annotations.md` step 2). Five renders write filings today: email (a thread's labels), Google Drive and PDF (a file in several folders), Lightroom (keywords and collections) and contacts (a group's members). Each writes the same row the applet writes for a person's filing, a thing under a label, into its own render store, since a source's labels stay the source's (`annotations.md` principle 6). The search and the tree read a source's labels and a person's through one reader, so `label:Work` finds both. Open question 8 is how.

## Open questions

- [ ] **1. Remove the columns outright?** Leaning yes (Thad, 2026-11-30): this plan removes them once the path column lands. The other way is to keep them as copies the index fills from the nodes: less work, but five columns that each mean something different per source stay.
- [x] **2. Claude's org and account.** Answered 2026-12-01: one source lists every org its login belongs to (`claude/INGEST.md`, `/organizations`), so the org is a node. One source is one login, so the account is no level. The uuid in `account` on 3 TNG rows is that account's own id where its email is unknown, not an org's.
- [ ] **3. Which search key does an attribute answer to?** For example `type:running` for Garmin, or a key named for each attribute.
- [x] **4. Facebook's "Facebook group".** Answered 2026-12-01: it is the name a post gets when the export does not say its group, and the render records a problem for it (`facebook_render/src/posts.rs`). As a node it would put unrelated groups' posts in one place, so such a post goes in no group node.
- [ ] **5. Are Beeper's accounts a level?** Each chat belongs to one bridged account. If Beeper's app shows one inbox across accounts with the account as a filter, the account is an attribute. To be checked against Beeper's app before step 2 touches Beeper.
- [ ] **6. Does a reaction's row sit under its message?** The companion plan's open question 3. Today it sits under the document, and the message is named only inside `upstream_id`. Upstream shows a reaction on its message, and each reaction is on one message, so it passes this plan's test. Its own step if yes.
- [x] **7. `org_uuid` in the UI.** Answered 2026-12-01: only the Org cell's tooltip reads it (`GridCard.ce.vue`). It goes with the column in step 4.
- [ ] **8. One shape for a label, two writers.** A source's label (a Gmail label, a Lightroom keyword) is upstream's and is rebuilt on every render; a person's is kept in `datalib_curated/` and no render may touch it. Recommended: one row shape and one reader, written by the renders into their own stores and by the Annotations applet into its own, never one store for both. Decide with the Annotations plan, whose principle 6 says the same, before step 6.
