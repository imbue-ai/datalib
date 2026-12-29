// The source catalog the "+ Data Source" picker renders, and the form
// descriptors the wizard fills in. Before adding a source here, read
// docs/dev/wizard_design.md (how a form is laid out and worded),
// docs/dev/config_model.md (what the form writes) and
// docs/dev/wizard_file_pickers.md (a path field offers a native picker).

import { shallowRef } from "vue";
import type { PackageApplet, PackageCommand } from "@/api";
import { NAME_IT_HELP } from "./accountNaming";

/// A form field, mapped onto a dotted path into a step's `params` tree
/// (`api.channels` → `[steps.params.api] channels`).
export type FieldPhase = "download" | "render";

type FieldBase = {
  target: string;
  label: string;
  help?: string;
  phase?: FieldPhase;
  /// Only shown, and only written, while the `bool` field at this
  /// target is on.
  requires?: string;
  /// A download field whose value the render step needs too, written
  /// into the render step's params at this target as well: Apple Photos'
  /// library, where the photos applet finds the pictures.
  alsoRender?: string;
};

export type Field =
  | ({ kind: "text" } & FieldBase & {
        required?: boolean;
        /// The field names an environment variable holding a secret.
        /// Drawn as the default variable's name with a copy button, and
        /// the box only for someone who uses another name.
        envVar?: { default: string; holds: string };
        /// Renders as the latchkey-account control rather than a bare
        /// text box: a box that lists the accounts latchkey has stored
        /// for the entry's `credentialService` and still takes typing,
        /// with the sign-in tabs under it.
        ///
        /// Typing matters. latchkey may hold an account this server
        /// can't enumerate (no keyring access, latchkey not installed),
        /// and a list that came back empty must not be the only way in.
        /// The value written is the account string either way.
        latchkey?: boolean;
      })
  /// A path on the machine running the backend.
  ///
  /// **A path field must offer a native OS picker** — the rule, and
  /// the checklist for adding one, are in
  /// `docs/dev/wizard_file_pickers.md`. In the desktop app the wizard
  /// opens a real dialog (`ui/src/desktop.ts::pickPath`); in a plain
  /// browser it can't, and the typed input is all there is until a
  /// `GET /api/fs/browse` endpoint exists — `<input type=file>` is no
  /// substitute, since a browser never yields a filesystem path.
  | ({ kind: "path" } & FieldBase & {
        required?: boolean;
        picks?: "file" | "dir";
        /// Dialog title. Name the thing being chosen ("Choose your
        /// WhatsApp backup folder"), not the widget ("Select folder").
        pickTitle?: string;
        /// `picks: "file"` only — extensions to filter on, no dot. The
        /// typed input stays the escape hatch for anything the filter
        /// wrongly excludes.
        extensions?: string[];
        /// The folder the thing is almost always in, where the app that
        /// owns it keeps it (`~/Library/Messages`). The picker opens
        /// there while the field is empty, and the help text, which must
        /// name it, shows it with a copy button beside it.
        startIn?: string;
        /// macOS keeps this path private, and choosing it in the picker
        /// is what grants access. Drawn as a card that says so, under
        /// this title.
        guarded?: string;
      })
  /// A closed set of values — one Rust enum, one dropdown. Prefer this
  /// over `text` whenever the backend parses the string against a fixed
  /// list: a typo becomes unreachable rather than a sync-time error,
  /// and the options themselves carry the documentation the help text
  /// would otherwise have to spell out.
  ///
  /// `default` must be one of `options` and is what the form starts on,
  /// so the value is always written explicitly — there is no "unset"
  /// choice. Keep it equal to the backend's own default.
  | ({ kind: "select" } & FieldBase & {
        options: { value: string; label: string }[];
        default: string;
      })
  | ({ kind: "date" } & FieldBase)
  | ({ kind: "bool" } & FieldBase & { default?: boolean })
  /// `default` pre-fills the box on a **new** source only, and is
  /// deliberately not applied when editing an existing one.
  | ({ kind: "int" } & FieldBase & { default?: number })
  /// A byte count. Stored and written as plain bytes, like an `int`,
  /// but drawn as a number beside a B/KB/MB/GB unit so nobody has to
  /// count zeros. The label should therefore not say "(bytes)".
  | ({ kind: "bytes" } & FieldBase & { default?: number })
  | ({ kind: "string_list" } & FieldBase & {
        /// Offer a picker, alongside the comma-separated box, that a
        /// "Load" button fills from `POST /api/probe` with this list:
        /// every label, only the ones a render filter can match, an
        /// account's conversations (a Claude chat, a Slack DM), or a
        /// workspace's channels.
        probe?: ProbeNoun;
      });

/// What a `probe:` field is a picker *of*: the list its "Load" asks the
/// provider for. Mirrors `ProbeList` in datalib/backend/probe/src/lib.rs.
/// The wizard says `labels` and `mailboxes` in the source's own word for
/// them (`CatalogEntry.mailboxNoun`), the rest as written.
export type ProbeNoun =
  | "labels"
  | "mailboxes"
  | "conversations"
  | "channels"
  | "calendars"
  | "addressbooks"
  | "teams"
  | "projects"
  | "servers";

/// One answer to a section's question. Choosing it writes `sets` and
/// shows `fields` under it; the fields of the answers not chosen are
/// emptied, so an answer is the whole of what it says.
export type Answer = {
  label: string;
  help?: string;
  sets?: Record<string, boolean>;
  fields?: string[];
};

/// A heading and the controls under it: either a question with
/// `answers`, or `fields` drawn as they are. `advanced` puts it inside
/// Advanced options. docs/dev/wizard_design.md says what goes where.
export type Section = {
  heading: string;
  help?: string;
  answers?: Answer[];
  fields?: string[];
  advanced?: boolean;
};

export type CatalogEntry = {
  /// The group's `type`: the thing mirrored (`slack`, `email`, …).
  /// Which of a step's params tables reach a live origin and which read
  /// files on disk is not recorded here: `ingestMethods.ts` answers that
  /// from the provider's own declaration, for this type and the params
  /// a form would write.
  type: string;
  /// The params table that selects this entry's ingest method when no
  /// field or preset names it — `api` for a live service whose knobs
  /// are all optional, so that a form with nothing filled in still
  /// writes `api = {}`. A file-backed method has a required `path`
  /// field and needs none.
  method?: string;
  label: string;
  blurb: string;
  /// Matched by the picker's filter box alongside label and type.
  keywords: string[];
  /// Grouping in the picker. `package` is every entry a package added.
  kind: "api" | "export" | "local" | "package";
  /// `ui/src/assets/<icon>.svg`, or null for the per-kind fallback.
  icon: string | null;
  /// Seeds the source name, and thus the step ids and artifact paths.
  defaultName: string;
  /// The greyed-out example in the wizard's Name box. Write what a
  /// person would actually call this source — "WhatsApp old phone", not
  /// "whatsapp" — since the name is display text and telling someone
  /// their choices are wider than the id is the whole job of the hint.
  /// Where somebody plausibly has two, say which one this is: that is
  /// the case the name exists for, and the id cannot carry it.
  /// Nothing is pre-filled from it: a blank name still falls back to
  /// the id.
  nameHint: string;
  /// What this source calls a mailbox on its own screens — Gmail says
  /// "labels", every other mail client "folders" — used in the
  /// sentences around a `labels`/`mailboxes` picker. Defaults to
  /// "folders".
  mailboxNoun?: "labels" | "folders";
  /// False → in the picker for completeness, but no form exists yet.
  wizard: boolean;
  /// False for a download-only provider, whose render step writes no
  /// documents and only counts the source's items for the Manage screen.
  /// It always gets that step, and the wizard offers no choice to render
  /// and no search steps, since there is no markdown to search.
  rendersDocuments?: boolean;
  /// The latchkey service name, when the source needs credentials. The
  /// wizard shows its account row only while the params the form
  /// would write reach an origin (`ingestReach`): an import has nothing
  /// to log in to.
  credentialService?: string;
  /// More latchkey services the download reaches, each needing the same
  /// account as `credentialService`: Google Drive's Docs, Sheets and
  /// Slides. One "Sign in with browser" signs in to every one in turn,
  /// and a missing OAuth client is pasted once for all of them
  /// (`multiSignIn.ts`). `label` is the name a person knows it by.
  credentialAlso?: { service: string; label: string }[];
  /// How to register `credentialService` with latchkey when latchkey
  /// has never heard of it, so that a browser login exists at all. The
  /// login flow belongs to the *service* and is fixed when it is
  /// registered, so this is the only moment it can be chosen; a name
  /// latchkey already holds is left exactly as its owner set it up.
  credentialRegister?: import("@/api").ServiceRegistration;
  /// Shown beside the Connect button, when connecting this way costs
  /// something the person should decide about before clicking, or the
  /// sign-in page asks for a choice the download depends on.
  credentialConnectWarning?: string;
  /// The "Paste a key" tab. `help` says where the credential
  /// comes from; `headers` replaces the shape latchkey's own example
  /// gives, for a service whose example is wrong — `{secret}` marks
  /// where the pasted value goes (see `credentialShape.ts`).
  /// `accountSuffix` follows the username in the name the credential is
  /// offered under, for entries that share one service but want
  /// different credentials: Fastmail Contacts and Calendar both use
  /// `fastmail-dav`, and a read-only app password covers only one.
  credentialPaste?: { help?: string; headers?: string[]; accountSuffix?: string };
  /// Dotted params path whose presence identifies this entry among the
  /// several that share one `type`. Undefined on a type with only one
  /// entry, which is nearly all of them.
  ///
  /// Order matters: [`catalogForStep`] takes the first entry whose key
  /// is present, so a more specific key must come first in `CATALOG`.
  variantKey?: string;
  /// Field targets of which at least one must be filled in, for a type
  /// whose methods combine (lightroom's catalog and backups folder), so
  /// no one of them is `required` alone.
  requiresOneOf?: string[];
  /// Params this entry always writes, with no field to edit them.
  preset?: Preset[];
  /// Offer "Check connection", and a "Load" on every `probe:` field.
  /// Requires a probe of the type on the backend side: a package's
  /// `probe` command, or `datalib-step probe <type>`
  /// (`datalib/backend/datalib_step/src/probe.rs`).
  canProbe?: boolean;
  /// One sentence above the form on what this source copies, where
  /// the tile's blurb does not say enough.
  intro?: string;
  /// "Before you start": what the person has to have in hand, for a
  /// source that cannot be set up from this dialog alone. A `needs`
  /// item may hold `code` in backticks. `terminalSignIn` says the steps
  /// are latchkey commands, which cannot reach a protected library.
  before?: { text: string; needs: string[]; terminalSignIn?: boolean };
  /// The form, top to bottom. A field no section names is an advanced
  /// one, drawn under its own label in Advanced options.
  sections?: Section[];
  fields?: Field[];
  /// Set on an entry a package added (docs/dev/packages.md): its steps
  /// run the package's programs instead of `datalib-step`.
  package?: PackageOrigin;
  /// The id of the built-in applet that shows this source's data
  /// (`builtinApplets.ts`), which the form offers to turn on.
  applet?: string;
};

/// Which package an entry came from, where it is unpacked relative to the
/// data root, the command each of its steps runs inside it, by function
/// (`ingest`, `render_markdown`, `render_time_series`), the slots of each
/// lock those steps hold, and the applets a source of it gets.
export type PackageOrigin = {
  id: string;
  name: string;
  version: string;
  dir: string;
  commands: Record<string, PackageCommand>;
  locks: Record<string, number>;
  applets: PackageApplet[];
};

/// A fixed params value, written without being asked about. See
/// [`CatalogEntry.preset`].
export type Preset = {
  target: string;
  value: string | number | boolean;
  /// Which step it lands on. Defaults to `download`, like a field.
  phase?: FieldPhase;
};

/// Fields are kept inline per entry rather than factored out, even
/// where two entries agree — the design's whole point is that a
/// descriptor is data owned by one provider, not a class hierarchy.
export const CATALOG: CatalogEntry[] = [
  {
    type: "slack",
    method: "api",
    label: "Slack",
    blurb: "Copy channels and DMs from one Slack workspace.",
    keywords: ["slack", "chat", "workspace", "channels", "messages"],
    kind: "api",
    icon: "slack",
    defaultName: "slack",
    nameHint: "Work Slack",
    wizard: true,
    credentialService: "slack",
    canProbe: true,
    sections: [
      {
        heading: "Which channels?",
        answers: [
          { label: "Every channel I'm in", sets: { "api.all_channels": false } },
          {
            label: "Every channel in the workspace",
            help: "Including ones you haven't joined.",
            sets: { "api.all_channels": true },
          },
          // No `sets`: a channel list wins over `all_channels` in the
          // downloader, so a config holding both is this answer.
          { label: "Only the channels I choose", fields: ["api.channels"] },
        ],
      },
      { heading: "All of each channel?", fields: ["api.scope"] },
      {
        heading: "Direct messages?",
        answers: [
          {
            label: "Leave them out",
            help: "DMs are the most private part of a workspace.",
            sets: { "api.dms": false },
          },
          {
            label: "All my direct messages",
            help:
              "One-to-one and group conversations. Each is read in full once; after that, a sync " +
              "reads the ones open in Slack's sidebar with new messages, and the closed ones once a day.",
            sets: { "api.dms": true },
          },
          {
            label: "Only the conversations I choose",
            sets: { "api.dms": true },
            fields: ["api.dm_conversations"],
          },
        ],
      },
      {
        heading: "How far back?",
        answers: [
          { label: "Everything" },
          { label: "Only messages since a date I choose", fields: ["api.since"] },
        ],
      },
      { heading: "Files people shared", fields: ["api.media", "common.blob_size_limit_bytes"] },
      { heading: "Archived channels", fields: ["api.archived"], advanced: true },
      { heading: "Custom emoji", fields: ["api.custom_emoji"], advanced: true },
    ],
    fields: [
      {
        kind: "string_list",
        probe: "channels",
        target: "api.channels",
        label: "Channels",
        help: "A channel named here is copied whether or not you're a member of it.",
      },
      {
        kind: "select",
        target: "api.scope",
        label: "Copy",
        default: "every_conversation",
        options: [
          { value: "every_conversation", label: "Everything in those channels" },
          { value: "involves_me", label: "Only the channels that involve me" },
        ],
        help:
          "The second copies only the channels where you're mentioned, you posted, or someone " +
          "wrote @here or @channel, from a day before. A first sync takes minutes rather than " +
          "hours. Direct messages follow the next question either way.",
      },
      {
        kind: "date",
        target: "api.since",
        label: "Start date",
        help: "Choosing an earlier date later brings in the older messages on the next sync.",
      },
      {
        kind: "bool",
        target: "api.media",
        label: "Download them",
        default: true,
        help: "Off keeps each file's name and details, without the file.",
      },
      {
        kind: "bytes",
        target: "common.blob_size_limit_bytes",
        requires: "api.media",
        label: "Skip files bigger than",
        default: 5_000_000,
        help:
          "A few very large uploads usually take most of the disk space and hold little text. " +
          "Clear the number for no limit; raising it later brings in the files it skipped.",
      },
      {
        kind: "bool",
        target: "api.all_channels",
        label: "Include channels you're not a member of",
        default: false,
        help: "Ignored when Channels is set.",
      },
      {
        kind: "bool",
        target: "api.custom_emoji",
        label: "Download the workspace's custom emoji",
        default: true,
        help:
          "Each emoji's picture, so a message shows it. A large workspace can have " +
          "thousands. Off shows a custom emoji as its :name: and keeps any already downloaded.",
      },
      {
        kind: "bool",
        target: "api.archived",
        label: "Copy archived channels too",
        default: false,
        help:
          "Use it with every channel in the workspace: Slack drops almost everyone from a " +
          "channel it archives, so with every channel you're in it adds almost nothing. Each " +
          "archived channel is copied once. One you choose by name is copied either way.",
      },
      {
        kind: "bool",
        target: "api.dms",
        label: "Download direct messages",
        default: false,
        help:
          "Your 1:1 and group DMs, alongside the channels above. Off by default — DMs are " +
          "the most private thing in a workspace, so copying them is opt-in.",
      },
      {
        kind: "string_list",
        probe: "conversations",
        target: "api.dm_conversations",
        requires: "api.dms",
        label: "Conversations",
        help:
          "A link to a conversation works too: right-click it in Slack's sidebar and choose " +
          "Copy link.",
      },
      {
        kind: "int",
        target: "api.refresh_window_days",
        label: "Edit-catcher window (days)",
        help:
          "Re-queries the trailing N days of channels that already have history, for edits, " +
          "reactions and deletions. Not a range bound. Empty is 30; 0 turns it off.",
      },
      {
        kind: "int",
        target: "api.refresh_every_minutes",
        label: "Re-query that window every (minutes)",
        help:
          "How long after the last re-query a sync re-queries a conversation's window again. Lower " +
          "shows edits, reactions and deletions sooner, and makes more requests, which Slack limits. " +
          "New messages are fetched on every sync either way. Empty is 1380 (23 hours); 0 " +
          "re-queries every sync.",
      },
      {
        kind: "int",
        target: "api.list_every_hours",
        label: "Re-read the user list and bookmarks every (hours)",
        help:
          "How long after the last read a sync reads the workspace's user list and bookmarks again. " +
          "A new author is looked up as their first message lands either way. Empty is 6; 0 re-reads every sync.",
      },
      {
        kind: "string_list",
        target: "api.involves_me",
        label: "What involves me",
        help:
          "With Copy set to the channels that involve you: any of mention, from_me, and " +
          "broadcast (@here and @channel). Empty is all three.",
      },
      {
        kind: "text",
        target: "api.context_before",
        label: "Start before the first one",
        help:
          "An offset such as -1d or -3h: how long before the oldest message that involves you " +
          "a channel is copied from. Empty is -1d.",
      },
      {
        kind: "text",
        target: "api.context_after",
        label: "Stop after each one",
        help:
          "An offset such as +1d: copy only this long after each message that involves you. " +
          "Empty copies up to now.",
      },
    ],
  },
  {
    type: "discord",
    method: "api",
    label: "Discord",
    blurb: "Copy your direct messages and the servers you choose.",
    keywords: ["discord", "chat", "server", "channels", "threads", "dms", "messages"],
    kind: "api",
    icon: "discord",
    defaultName: "discord",
    nameHint: "Personal Discord",
    wizard: true,
    intro:
      "Datalib reads Discord as you, through your own sign-in. Discord forbids automating a " +
      "personal account and may close one it catches, so decide whether that risk is worth it. " +
      "A sync only reads, one request at a time.",
    credentialService: "discord",
    credentialConnectWarning: "Discord may close an account it catches being automated.",
    // latchkey's own example is a bot's, which sees no direct messages
    // and may not list threads.
    credentialPaste: {
      headers: ["Authorization: {secret}"],
      help:
        "Your own account's token: the Authorization header of any request a signed-in " +
        "discord.com tab makes. A bot's token does not work here.",
    },
    canProbe: true,
    sections: [
      {
        heading: "Which servers?",
        answers: [
          { label: "None, only my direct messages", sets: { "api.all_servers": false } },
          {
            label: "Only the servers I choose",
            sets: { "api.all_servers": false },
            fields: ["api.servers", "api.channels"],
          },
          {
            label: "Every server I'm in",
            help: "A first sync of a big public server takes hours.",
            sets: { "api.all_servers": true },
          },
        ],
      },
      { heading: "Threads and forum posts", fields: ["api.threads"] },
      {
        heading: "Direct messages?",
        answers: [
          { label: "All my direct messages", sets: { "api.dms": true } },
          {
            label: "Only the conversations I choose",
            sets: { "api.dms": true },
            fields: ["api.dm_conversations"],
          },
          { label: "Leave them out", sets: { "api.dms": false } },
        ],
      },
      {
        heading: "How far back?",
        answers: [
          { label: "Everything", help: "Discord hands over 100 messages at a time." },
          { label: "Only messages since a date I choose", fields: ["api.since"] },
        ],
      },
      { heading: "Files people shared", fields: ["api.media", "common.blob_size_limit_bytes"] },
    ],
    fields: [
      {
        kind: "string_list",
        probe: "servers",
        target: "api.servers",
        label: "Servers",
      },
      {
        kind: "string_list",
        probe: "channels",
        target: "api.channels",
        label: "Only these channels",
        help: "Empty copies every channel you can read. A category copies the channels in it.",
      },
      {
        kind: "bool",
        target: "api.all_servers",
        label: "Copy every server",
        default: false,
      },
      {
        kind: "bool",
        target: "api.threads",
        label: "Copy them",
        default: true,
      },
      {
        kind: "bool",
        target: "api.dms",
        label: "Copy direct messages",
        default: true,
      },
      {
        kind: "string_list",
        probe: "conversations",
        target: "api.dm_conversations",
        requires: "api.dms",
        label: "Conversations",
        help: "A link to a conversation works too.",
      },
      {
        kind: "date",
        target: "api.since",
        label: "Start date",
        help: "Choosing an earlier date later brings in the older messages on the next sync.",
      },
      {
        kind: "bool",
        target: "api.media",
        label: "Download them",
        default: true,
        help: "Off keeps each file's name and details, without the file.",
      },
      {
        kind: "bytes",
        target: "common.blob_size_limit_bytes",
        requires: "api.media",
        label: "Skip files bigger than",
        default: 5_000_000,
        help: "Clear the number for no limit; raising it later brings in the files it skipped.",
      },
      {
        kind: "int",
        target: "api.refresh_window_days",
        label: "Edit-catcher window (days)",
        help:
          "Re-reads the trailing N days of conversations that already have history, for edits, " +
          "reactions and deletions. Not a range bound. Empty is 7; 0 turns it off.",
      },
      {
        kind: "int",
        target: "api.refresh_every_minutes",
        label: "Re-read that window every (minutes)",
        help:
          "How long after the last re-read a sync re-reads a conversation's window again. New " +
          "messages are fetched on every sync either way. Empty is 360; 0 re-reads every sync.",
      },
      {
        kind: "int",
        target: "api.list_every_hours",
        label: "List roles and threads every (hours)",
        help:
          "How long after the last listing a sync lists a server's roles and a channel's threads " +
          "again. Empty is 6; 0 lists them every sync.",
      },
    ],
  },
  {
    type: "claude",
    variantKey: "api",
    method: "api",
    label: "Claude",
    blurb: "Copy your claude.ai conversations and projects.",
    keywords: ["claude", "anthropic", "chat", "llm", "conversations"],
    kind: "api",
    icon: "claude",
    defaultName: "claude",
    nameHint: "Claude Account 1",
    wizard: true,
    credentialService: "claude-ai",
    // The whole claude.ai credential is the `sessionKey` cookie, so
    // cookie-capture is the flow that fits.
    credentialRegister: {
      base_api_url: "https://claude.ai/",
      login_url: "https://claude.ai/login",
      login_flow: "cookie-capture",
      login_flow_params: { cookieKeys: ["sessionKey"] },
    },
    // Kept to one line on purpose: the point is that clicking has a
    // cost, not why (the captured cookie and the session in the person's
    // everyday browser log each other out).
    credentialConnectWarning: "Signing in again may log out your other claude.ai session.",
    // latchkey offers a service it did not ship the generic Bearer
    // example; claude.ai's credential is the cookie.
    credentialPaste: {
      headers: ["Cookie: sessionKey={secret}"],
      help:
        "The sessionKey cookie from a signed-in claude.ai tab: DevTools → Application → " +
        "Cookies → https://claude.ai → sessionKey → Value.",
    },
    canProbe: true,
    sections: [
      {
        heading: "Which conversations?",
        answers: [
          { label: "All of them" },
          {
            label: "Only the conversations I choose",
            help: "Useful for a first sync of a large account.",
            fields: ["api.conv_uuids"],
          },
          { label: "Only conversations updated since a date I choose", fields: ["api.since"] },
        ],
      },
      { heading: "Projects", fields: ["api.projects"] },
      { heading: "Cowork", fields: ["api.cowork"] },
      { heading: "Deleted chats", fields: ["when_deleted_upstream"] },
    ],
    fields: [
      {
        kind: "text",
        latchkey: true,
        target: "latchkey_settings.account",
        label: "Claude account",
        help: NAME_IT_HELP,
      },
      {
        kind: "date",
        target: "api.since",
        label: "Start date",
      },
      {
        kind: "bool",
        target: "api.projects",
        label: "Also copy Claude Projects",
        default: true,
        help: "Each project's description, custom instructions and knowledge documents.",
      },
      {
        kind: "bool",
        target: "api.cowork",
        label: "Also copy Cowork tasks",
        default: true,
        help: "Each task that ran in the cloud, as a conversation: your prompts, Claude's steps and its answers.",
      },
      {
        kind: "int",
        target: "api.max_conversations_per_run",
        label: "Most conversations to fetch per sync",
        help: "The ones never fetched come first; the next sync fetches the rest. Empty is no limit.",
      },
      {
        kind: "int",
        target: "api.refetch_newest_conversations",
        label: "Fetch the N newest again each sync",
        help: "Even when updated_at says they have not changed, in each org. Empty fetches only what changed.",
      },
      {
        kind: "int",
        target: "api.seconds_between_requests",
        label: "Seconds between requests",
        help: "Empty waits none; a rate limit is still waited out.",
      },
      {
        kind: "string_list",
        probe: "conversations",
        target: "api.conv_uuids",
        label: "Conversations",
        help: "Chat links work too: paste one in the box.",
      },
      {
        kind: "select",
        target: "when_deleted_upstream",
        label: "When a chat is deleted on claude.ai",
        default: "delete_local_copy",
        options: [
          { value: "delete_local_copy", label: "Delete my copy too" },
          { value: "keep_local_copy", label: "Keep my copy" },
        ],
        help:
          "Keep your copy if you mean to delete chats there for privacy and still have them " +
          "here. Check the copy before you delete anything: it can't be downloaded again.",
      },
    ],
  },

  {
    type: "chatgpt",
    // Before the export entry: a step with an `api` table beside its
    // `export` is this one, the API seeded from the export.
    variantKey: "api",
    method: "api",
    label: "ChatGPT",
    blurb: "Copy your ChatGPT conversations.",
    keywords: ["chatgpt", "openai", "gpt", "chat", "llm", "conversations"],
    kind: "api",
    icon: "chatgpt",
    defaultName: "chatgpt",
    nameHint: "ChatGPT Account 1",
    wizard: true,
    credentialService: "chatgpt",
    // The credential is the bearer token chatgpt.com's own session
    // endpoint hands the page, so token-capture is the flow that fits.
    // Same registration `docs/user/sources/chatgpt.md` gives by hand.
    credentialRegister: {
      base_api_url: "https://chatgpt.com/",
      login_url: "https://chatgpt.com/auth/login",
      login_flow: "token-capture",
      login_flow_params: {
        tokenUrl: "https://chatgpt.com/api/auth/session",
        tokenField: "accessToken",
      },
    },
    canProbe: true,
    sections: [
      {
        heading: "Which conversations?",
        answers: [
          { label: "All of them" },
          {
            label: "Only the conversations I choose",
            help: "Useful for a first sync of a large account.",
            fields: ["api.conv_uuids"],
          },
          { label: "Only conversations updated since a date I choose", fields: ["api.since"] },
        ],
      },
      {
        heading: "Start from an export?",
        answers: [
          { label: "No, download every conversation" },
          {
            label: "Yes, read a ChatGPT data export first",
            help:
              "Copies every conversation the export holds without asking chatgpt.com, so only " +
              "what changed after it is downloaded. Ask for one in ChatGPT's Settings → Data " +
              "controls → Export data.",
            fields: ["export.path"],
          },
        ],
      },
      { heading: "Deleted chats", fields: ["when_deleted_upstream"] },
    ],
    fields: [
      {
        kind: "text",
        latchkey: true,
        target: "latchkey_settings.account",
        label: "ChatGPT account",
        help: NAME_IT_HELP,
      },
      {
        kind: "path",
        picks: "file",
        pickTitle: "Choose the ChatGPT export .zip",
        extensions: ["zip"],
        target: "export.path",
        label: "Export file",
        help:
          "The .zip as it downloaded, ~/Downloads/chatgpt-export.zip say, or the folder you " +
          "unzipped it into. A newer export can replace it at any time.",
      },
      {
        kind: "date",
        target: "api.since",
        label: "Start date",
      },
      {
        kind: "string_list",
        probe: "conversations",
        target: "api.conv_uuids",
        label: "Conversations",
        help: "Chat links work too: paste one in the box.",
      },
      {
        kind: "int",
        target: "api.max_conversations_per_run",
        label: "Most conversations to fetch per sync",
        help: "The ones never fetched come first; the next sync fetches the rest. Empty is no limit.",
      },
      {
        kind: "int",
        target: "api.refetch_newest_conversations",
        label: "Fetch the N newest again each sync",
        help: "Even when update_time says they have not changed. Empty fetches only what changed.",
      },
      {
        kind: "int",
        target: "api.seconds_between_requests",
        label: "Seconds between requests",
        help: "Empty waits none; a rate limit is still waited out.",
      },
      {
        kind: "int",
        target: "api.max_listing_pages",
        label: "Stop listing after (pages of 100)",
        help: "A listing cut short deletes nothing here. Empty lists them all.",
      },
      {
        kind: "select",
        target: "when_deleted_upstream",
        label: "When a chat is deleted on chatgpt.com",
        default: "delete_local_copy",
        options: [
          { value: "delete_local_copy", label: "Delete my copy too" },
          { value: "keep_local_copy", label: "Keep my copy" },
        ],
        help:
          "Keep your copy if you mean to delete chats there for privacy and still have them " +
          "here. Check the copy before you delete anything: it can't be downloaded again.",
      },
    ],
  },

  {
    type: "github",
    method: "api",
    label: "GitHub",
    blurb: "Copy pull requests and their review threads.",
    keywords: ["github", "pr", "pull request", "code", "review"],
    kind: "api",
    icon: "github",
    defaultName: "github",
    nameHint: "Work GitHub",
    wizard: true,
    intro:
      "Each pull request becomes a document you can read and search, with its comments and " +
      "reviews. Issues and code are not copied.",
    credentialService: "github",
    // What latchkey's GitHub login does: it ticks nearly every scope on
    // GitHub's token form and leaves the expiry at the form's 30 days
    // (`services/github.js` in latchkey).
    credentialConnectWarning:
      "Signing in creates a token on your GitHub account that can also change and delete " +
      "things, and that expires in 30 days. Copying only reads.",
    credentialPaste: {
      help:
        "Make a token at github.com/settings/tokens. A classic token with the repo scope reads " +
        "every repository you can. A fine-grained one reads only the repositories you pick, " +
        "and needs read access to their pull requests.",
    },
    canProbe: true,
    sections: [
      {
        heading: "Which pull requests?",
        answers: [
          {
            label: "Every one I'm part of",
            help: "The ones you opened, commented on or were mentioned in, in any repository.",
          },
          { label: "Only the pull requests I choose", fields: ["api.pull_requests"] },
        ],
      },
    ],
    fields: [
      {
        kind: "string_list",
        target: "api.pull_requests",
        label: "Pull requests",
        help: "Paste a pull request's link, or write it as owner/repo#123.",
      },
      {
        kind: "int",
        target: "api.refresh_window_days",
        label: "Search back (days)",
        help:
          "Each sync searches only the stretch of time no earlier search covered, back this " +
          "many days. Empty or 0 is no limit.",
      },
      {
        kind: "int",
        target: "api.max_prs",
        label: "Pull requests per sync",
        help: "Fetch at most this many in one sync; the rest wait for the next. Empty is no cap.",
      },
    ],
  },
  // GitLab is listed for completeness; no form yet.
  {
    type: "gitlab",
    method: "api",
    label: "GitLab",
    blurb: "Copy merge requests and their discussions.",
    keywords: ["gitlab", "mr", "code"],
    kind: "api",
    icon: "gitlab",
    defaultName: "gitlab",
    nameHint: "Work GitLab",
    wizard: false,
    credentialService: "gitlab",
  },
  {
    type: "notion",
    method: "api",
    label: "Notion",
    blurb: "Copy pages and comment threads.",
    keywords: ["notion", "wiki", "docs", "pages"],
    kind: "api",
    icon: "notion",
    defaultName: "notion",
    nameHint: "Team Notion",
    wizard: true,
    intro:
      "Each page becomes a document you can read and search, with its comments and attached " +
      "files. Database rows come along as pages.",
    credentialService: "notion",
    // latchkey's example stores the token alone, but Notion refuses a
    // request without `Notion-Version`, and the version has to be stored
    // with the token: one sent beside the stored one joins it and Notion
    // refuses the pair (notion/INGEST.md). Keep it equal to the version
    // INGEST.md names.
    credentialPaste: {
      headers: ["Authorization: Bearer {secret}", "Notion-Version: 2026-03-11"],
      help:
        "Make a personal access token at notion.so/profile/integrations; it starts ntn_. " +
        "An internal integration works too, but copies only the pages shared with it.",
    },
    canProbe: true,
    sections: [
      {
        heading: "Which pages?",
        answers: [
          { label: "Every page I can see" },
          {
            label: "Only the pages I choose",
            help:
              "Each page or database and everything inside it: sub-pages at any depth and a " +
              "database's rows. Pages a chosen page links to or @-mentions come too, but not " +
              "what is inside them.",
            fields: ["api.roots"],
          },
        ],
      },
      {
        heading: "Comments and files",
        fields: ["api.comments", "api.attachments"],
        advanced: true,
      },
    ],
    fields: [
      {
        kind: "string_list",
        target: "api.roots",
        label: "Pages",
        help: "Paste a page's or a database's link, or its id.",
      },
      { kind: "bool", target: "api.comments", label: "Copy comments", default: true },
      { kind: "bool", target: "api.attachments", label: "Copy attached files", default: true },
      {
        kind: "int",
        target: "api.refresh_window_days",
        label: "Re-list edits from the last (days)",
        help:
          "Whole-workspace copy only: each sync lists pages edited this many days before the " +
          "newest it has seen, so a page shared with you late is still found. Empty is 0.",
      },
      {
        kind: "int",
        target: "api.max_pages",
        label: "Stop after (pages)",
        help: "A guard against a copy that reaches further than meant. Empty is no limit.",
      },
    ],
  },
  {
    type: "linear",
    method: "api",
    label: "Linear",
    blurb: "Copy issues, comments, projects and documents from one Linear workspace.",
    keywords: ["linear", "issues", "tickets", "projects", "tracker"],
    kind: "api",
    icon: "linear",
    defaultName: "linear",
    nameHint: "Work Linear",
    wizard: true,
    // Download-only: the copy is Linear's own objects, kept as they
    // came, and nothing is rendered.
    rendersDocuments: false,
    credentialService: "linear",
    canProbe: true,
    sections: [
      {
        heading: "Which issues?",
        answers: [
          { label: "The whole workspace" },
          {
            label: "Only the teams and projects I choose",
            help: "Most issues belong to a team and no project, so choose their teams.",
            fields: ["api.teams", "api.projects"],
          },
        ],
      },
    ],
    fields: [
      {
        kind: "string_list",
        probe: "teams",
        target: "api.teams",
        label: "Teams",
        help: "Every issue in these teams, and the projects they work on.",
      },
      {
        kind: "string_list",
        probe: "projects",
        target: "api.projects",
        label: "Projects",
        help: "Every issue in these projects, whichever team it is in.",
      },
    ],
  },
  {
    type: "todoist",
    method: "api",
    label: "Todoist",
    blurb: "Copy your Todoist projects, tasks and comments.",
    keywords: ["todoist", "tasks", "todo", "to-do", "projects"],
    kind: "api",
    icon: "todoist",
    defaultName: "todoist",
    nameHint: "Personal Todoist",
    wizard: true,
    intro:
      "Each project becomes a document you can read and search: its sections, its tasks " +
      "and their comments.",
    credentialService: "todoist",
    credentialPaste: {
      help: "The API token is in Todoist under Settings → Integrations → Developer.",
    },
    canProbe: true,
    sections: [
      {
        heading: "Completed tasks?",
        answers: [
          {
            label: "Copy them too",
            help: "The first sync reads back to the day you joined, a quarter at a time.",
            sets: { "api.completed": true },
          },
          { label: "Only open tasks", sets: { "api.completed": false } },
        ],
      },
    ],
    fields: [
      { kind: "bool", target: "api.completed", label: "Copy completed tasks", default: true },
      {
        kind: "date",
        target: "api.since",
        label: "Completed since",
        requires: "api.completed",
        help:
          "How far back the first sync reads completed tasks. Empty reads back to the day " +
          "the account joined Todoist.",
      },
    ],
  },

  {
    type: "granola",
    method: "mcp",
    label: "Granola",
    blurb: "Copy your meeting notes: Granola's summaries, your notes and the transcripts.",
    keywords: ["granola", "meetings", "meeting notes", "transcripts", "calls", "notes"],
    kind: "api",
    icon: "granola",
    defaultName: "granola",
    nameHint: "Work Granola",
    wizard: true,
    intro:
      "Each meeting becomes a document you can read and search: Granola's summary, the " +
      "notes you typed, and the transcript. On Granola's free plan only the last 30 days " +
      "come, without transcripts.",
    credentialService: "granola-mcp",
    canProbe: true,
    sections: [
      {
        heading: "Whose meetings?",
        answers: [
          {
            label: "Mine and the ones shared with me",
            sets: { "mcp.workspace_notes": false },
          },
          {
            label: "Also every note my workspace can see",
            help: "Brings colleagues' meetings you were not in.",
            sets: { "mcp.workspace_notes": true },
          },
        ],
      },
      {
        heading: "How far back?",
        answers: [
          { label: "Everything" },
          { label: "Only meetings since a date I choose", fields: ["mcp.since"] },
        ],
      },
    ],
    fields: [
      {
        kind: "bool",
        target: "mcp.workspace_notes",
        label: "Copy the workspace's notes",
        default: false,
      },
      {
        kind: "date",
        target: "mcp.since",
        label: "Meetings since",
        help: "Empty copies every meeting Granola keeps.",
      },
    ],
  },

  {
    type: "baby_connect",
    method: "api",
    label: "Baby Connect",
    blurb: "Copy everything you logged for your children: feeds, sleeps, diapers and notes.",
    keywords: ["baby connect", "baby", "babyconnect", "tracker", "feeding", "sleep", "diaper"],
    kind: "api",
    icon: "baby_connect",
    defaultName: "baby_connect",
    nameHint: "Baby Connect",
    wizard: true,
    intro:
      "Each child's month becomes a document you can read and search: every entry, with " +
      "who logged it and the notes you typed. The first sync asks for one day at a time, " +
      "from your eldest child's birthday.",
    credentialService: "babyconnect",
    // A session is two cookies: `seacloud1`, set at sign-in, and `srf`,
    // which the home page's token must match.
    credentialRegister: {
      base_api_url: "https://app.babyconnect.com/",
      login_url: "https://app.babyconnect.com/login",
      login_flow: "cookie-capture",
      login_flow_params: { cookieKeys: ["seacloud1", "srf"] },
    },
    credentialConnectWarning:
      "Tick Remember Me when you sign in. Without it the session can end within a day, " +
      "and every sync after that fails until you sign in again.",
    fields: [
      {
        kind: "text",
        phase: "render",
        target: "time_zone",
        label: "Time zone",
        help:
          "Where you were when you logged, as a zone name such as America/Los_Angeles. " +
          "Baby Connect keeps times without one; empty reads them as UTC. Changing it " +
          "re-renders; it never re-downloads.",
      },
      {
        kind: "date",
        target: "api.since",
        label: "From",
        help: "The first day to copy. Empty starts at your eldest child's birthday.",
      },
      {
        kind: "date",
        target: "api.until",
        label: "Until",
        help: "The last day to copy. Empty copies up to today.",
      },
    ],
  },

  // ── the two `email` variants ──────────────────────────────────────
  //
  // Gmail must come before the JMAP entry: `variantKey` matching takes
  // the first hit, and a Gmail step has no `jmap` table to confuse it
  // — but a future entry keyed on something broader would.
  {
    type: "email",
    variantKey: "gmail",
    label: "Gmail",
    blurb: "Copy a Gmail account through Google's API.",
    keywords: ["gmail", "google", "email", "mail", "inbox", "labels"],
    kind: "api",
    icon: "gmail",
    defaultName: "gmail",
    nameHint: "Work Gmail",
    mailboxNoun: "labels",
    wizard: true,
    canProbe: true,
    credentialService: "google-gmail",
    preset: [
      // The presence of a `gmail` table is what selects this mode,
      // and a table needs a key. `user_id` is the one to spend: `me`
      // is both Gmail's meaning of "the authenticated user" and the
      // backend's own default, so writing it changes nothing except
      // making the mode explicit in the file.
      { target: "gmail.user_id", value: "me" },
      { target: "outlink_format", value: "gmail", phase: "render" },
    ],
    sections: [
      {
        heading: "Which mail?",
        answers: [
          { label: "The whole account" },
          { label: "Only the labels I choose", fields: ["only_extract_labels"] },
        ],
      },
      {
        heading: "How far back?",
        answers: [
          { label: "Everything" },
          { label: "Only mail since a date I choose", fields: ["gmail.since"] },
        ],
      },
      {
        heading: "Start from a Takeout?",
        answers: [
          { label: "No, download every message" },
          { label: "Yes, I have a Google Takeout of this account", fields: ["mbox.path"] },
        ],
      },
      { heading: "Large messages", fields: ["common.blob_size_limit_bytes"] },
    ],
    fields: [
      {
        kind: "text",
        latchkey: true,
        target: "latchkey_settings.account",
        label: "Google account",
        help:
          "Which stored Google login to copy. Leave it empty if only one is stored — " +
          "it is required only when the google-gmail service has more than one account, " +
          "and naming the wrong one copies the wrong mailbox.",
      },
      {
        kind: "string_list",
        probe: "labels",
        target: "only_extract_labels",
        label: "Labels",
        help:
          "A nested label is named in full (Work/Projects), and choosing a parent does not " +
          "include its children. A label added later brings in its mail on the next sync.",
      },
      {
        kind: "date",
        target: "gmail.since",
        label: "Start date",
        help:
          "The first sync lists only mail from this day on, so it takes minutes rather than " +
          "hours. Choosing an earlier date later brings in the older mail on the next sync.",
      },
      {
        kind: "path",
        picks: "dir",
        pickTitle: "Choose the folder holding your Google Takeout",
        target: "mbox.path",
        label: "Takeout folder",
        help:
          "The folder holding the Takeout's .zip or .tgz files as Google sent them, every part, " +
          "or the Mail folder of an unzipped one. " +
          "Messages in the Takeout are not downloaded again, so the first sync takes minutes " +
          "rather than hours. Mail newer than the Takeout, and every message's labels, still " +
          "come from Gmail.",
      },
      {
        kind: "bytes",
        target: "common.blob_size_limit_bytes",
        label: "Skip messages bigger than",
        help:
          "A skipped message keeps its headers and loses its body. Decide before the first " +
          "sync: raising the limit later does not go back for messages already skipped. Empty " +
          "means no limit.",
      },
      {
        kind: "string_list",
        probe: "mailboxes",
        phase: "render",
        target: "only_render_labels",
        label: "Render only these labels",
        help:
          "A narrower filter applied at render. Empty renders everything downloaded. Changing " +
          "it re-renders; it never re-downloads.",
      },
    ],
  },
  {
    type: "email",
    variantKey: "jmap",
    label: "Fastmail",
    blurb: "Copy a Fastmail mailbox over JMAP.",
    keywords: ["fastmail", "jmap", "email", "mail", "inbox", "folders"],
    kind: "api",
    icon: "fastmail",
    defaultName: "fastmail",
    nameHint: "Personal Fastmail",
    wizard: true,
    canProbe: true,
    credentialService: "fastmail",
    // Fastmail has no read-only OAuth scope, so the browser login can
    // read, change and send mail; a hand-made token is the way to less.
    credentialPaste: {
      help:
        "For read-only access, make an API token at app.fastmail.com → Settings → Privacy & " +
        "Security → Integrations → API tokens, with Read-only access ticked, and paste it " +
        "here. Web login signs in with full read and write access instead.",
    },
    preset: [
      // The JMAP server. A preset rather than a field because this
      // entry *is* Fastmail — a different host is a different service
      // and wants its own entry (the downloader hardcodes nothing:
      // everything after discovery comes off the session document).
      { target: "jmap.hostname", value: "api.fastmail.com" },
      { target: "outlink_format", value: "fastmail", phase: "render" },
    ],
    sections: [
      {
        heading: "Which mail?",
        answers: [
          { label: "The whole mailbox" },
          { label: "Only the folders I choose", fields: ["only_extract_labels"] },
        ],
      },
      { heading: "Large attachments", fields: ["common.blob_size_limit_bytes"] },
    ],
    fields: [
      {
        kind: "text",
        latchkey: true,
        target: "latchkey_settings.account",
        label: "Fastmail account",
        help: "Which stored Fastmail login to copy. Leave it empty if only one is stored.",
      },
      {
        kind: "string_list",
        probe: "labels",
        target: "only_extract_labels",
        label: "Folders",
        help:
          "A folder inside another is named in full (travel/portugal), and choosing a parent " +
          "does not include its children.",
      },
      {
        kind: "bytes",
        target: "common.blob_size_limit_bytes",
        label: "Skip attachments bigger than",
        help:
          "Attachments take most of a mailbox's disk space and hold almost none of its text. " +
          "Empty means no limit.",
      },
      {
        kind: "int",
        target: "jmap.blob_download_concurrency",
        label: "Message downloads in flight",
        help:
          "JMAP fetches each message body in its own request. Empty is the default; 1 is " +
          "strictly one at a time.",
      },
      {
        kind: "string_list",
        probe: "mailboxes",
        phase: "render",
        target: "only_render_labels",
        label: "Render only these folders",
        help:
          "A narrower filter applied at render. Empty renders everything downloaded. Changing " +
          "it re-renders; it never re-downloads.",
      },
    ],
  },
  {
    type: "email",
    variantKey: "apple_mail",
    label: "Apple Mail (Local)",
    blurb: "Copy the accounts of the Mail app on this Mac, from its own files.",
    keywords: ["apple", "mail", "email", "mac", "emlx", "inbox", "icloud"],
    kind: "local",
    icon: "apple_mail",
    defaultName: "apple-mail",
    nameHint: "Mail on this Mac",
    wizard: true,
    intro:
      "Copies the mail of every account in the Mail app on this Mac, with its mailboxes " +
      "and read state. " +
      "A message Mail has not downloaded yet is copied once Mail has it.",
    sections: [
      { heading: "Mail folder", fields: ["apple_mail.path"] },
      {
        heading: "Which mail?",
        answers: [
          { label: "Every mailbox" },
          { label: "Only the mailboxes I choose", fields: ["only_extract_labels"] },
        ],
      },
    ],
    fields: [
      {
        kind: "path",
        // Choosing the folder is what grants the app access to it on macOS
        // (docs/dev/wizard_file_pickers.md), as for ~/Library/Messages.
        picks: "dir",
        pickTitle: "Choose your Mail folder",
        startIn: "~/Library/Mail",
        required: true,
        target: "apple_mail.path",
        label: "Mail folder",
        guarded: "Let Datalib read your Mail folder",
        help: "The folder the Mail app keeps its mail in, ~/Library/Mail. A copy of it works too.",
      },
      {
        kind: "string_list",
        target: "only_extract_labels",
        label: "Mailboxes",
        help:
          "Named as Mail shows them. A mailbox inside another is named in full " +
          "([Gmail]/Sent Mail), and choosing a parent does not include its children.",
      },
      {
        kind: "text",
        target: "apple_mail.account",
        label: "Only this Mail account",
        help:
          "apple_mail.account: copy just this account, by the name of its folder under " +
          "~/Library/Mail/V10. Empty copies every account in Mail, each under its own id.",
      },
      {
        kind: "string_list",
        phase: "render",
        target: "only_render_labels",
        label: "Render only these mailboxes",
        help:
          "A narrower filter applied at render. Empty renders everything copied. Changing it " +
          "re-renders; it never copies again.",
      },
    ],
  },
  // The catch-all `email` entry, and deliberately last: it has no
  // `variantKey`, so it is what an email step matches when none of
  // the three above does — an mbox source, or a JMAP server that is not
  // Fastmail. No form, because the thing it stands for is "some other
  // way of getting mail", which is not one form.
  {
    type: "email",
    label: "Email (mbox or JMAP)",
    blurb: "A Google Takeout .mbox, or a JMAP server other than Fastmail.",
    keywords: ["email", "mail", "jmap", "imap", "mbox", "takeout"],
    kind: "api",
    icon: "email",
    defaultName: "email",
    nameHint: "Old mail archive",
    wizard: false,
  },
  // ── the `calendar` variants ───────────────────────────────────────
  //
  // Like `email`: one type, and an entry per way in, each keyed on its
  // own method table. Every method has a form, so there is no catch-all.
  {
    type: "calendar",
    variantKey: "google",
    method: "google",
    label: "Google Calendar",
    blurb: "Copy the calendars on a Google account through Google's API.",
    keywords: ["google", "calendar", "gcal", "events", "meetings", "schedule"],
    kind: "api",
    icon: "google_calendar",
    defaultName: "google_calendar",
    nameHint: "Work calendar",
    wizard: true,
    credentialService: "google-calendar",
    canProbe: true,
    sections: [
      {
        heading: "Which calendars?",
        answers: [
          { label: "Every calendar on the account", help: "Subscribed ones included." },
          { label: "Only the calendars I choose", fields: ["google.calendars"] },
        ],
      },
      {
        heading: "Which events?",
        answers: [
          { label: "All events" },
          { label: "Only events in a range of dates", fields: ["google.since", "google.until"] },
        ],
      },
    ],
    fields: [
      {
        kind: "text",
        latchkey: true,
        target: "latchkey_settings.account",
        label: "Google account",
        help:
          "Which stored Google login to copy. Leave it empty if only one is stored " +
          "for google-calendar.",
      },
      {
        kind: "string_list",
        probe: "calendars",
        target: "google.calendars",
        label: "Calendars",
        help: "A calendar added later is downloaded whole.",
      },
      {
        kind: "date",
        target: "google.since",
        label: "First day",
        help:
          "Only events with some part in the range are copied, and a series keeps only its " +
          "changed dates inside it.",
      },
      {
        kind: "date",
        target: "google.until",
        label: "Last day",
        help: "The last day, included. Leave empty for no end.",
      },
    ],
  },
  {
    type: "calendar",
    variantKey: "fastmail",
    method: "fastmail",
    label: "Fastmail Calendar",
    blurb: "Copy a Fastmail account's calendars over CalDAV.",
    keywords: ["fastmail", "calendar", "caldav", "events", "meetings", "schedule"],
    kind: "api",
    icon: "fastmail_calendar",
    defaultName: "fastmail_calendar",
    nameHint: "Personal calendar",
    wizard: true,
    // CalDAV takes an app password, which is its own latchkey service,
    // not the OAuth login the `fastmail` mail entry uses.
    credentialService: "fastmail-dav",
    credentialPaste: {
      help:
        "Your Fastmail address and an app password from app.fastmail.com → Settings → " +
        "Privacy & Security → Integrations → App passwords: Access “Calendars (CalDAV)”, " +
        "with Read-only access ticked. An API token won’t do: CalDAV refuses them.",
      accountSuffix: "calendar",
    },
    canProbe: true,
    sections: [
      {
        heading: "Which calendars?",
        answers: [
          { label: "Every calendar" },
          { label: "Only the calendars I choose", fields: ["fastmail.calendars"] },
        ],
      },
      {
        heading: "Which events?",
        answers: [
          { label: "All events" },
          {
            label: "Only events in a range of dates",
            fields: ["fastmail.since", "fastmail.until"],
          },
        ],
      },
    ],
    fields: [
      {
        kind: "text",
        latchkey: true,
        target: "latchkey_settings.account",
        label: "Fastmail account",
        help:
          "The name the app password is stored under in latchkey — “you@fastmail.com calendar”, " +
          "say. Leave it empty if only one is stored.",
      },
      {
        kind: "string_list",
        probe: "calendars",
        target: "fastmail.calendars",
        label: "Calendars",
        help: "A calendar added later is downloaded whole.",
      },
      {
        kind: "date",
        target: "fastmail.since",
        label: "First day",
        help:
          "Only events with some part in the range are copied, and a series keeps only its " +
          "changed dates inside it.",
      },
      {
        kind: "date",
        target: "fastmail.until",
        label: "Last day",
        help: "The last day, included. Leave empty for no end.",
      },
    ],
  },
  {
    type: "calendar",
    variantKey: "caldav",
    label: "Calendar (CalDAV)",
    blurb: "Copy the calendars on any CalDAV server: iCloud, Nextcloud, Radicale, ….",
    keywords: ["calendar", "caldav", "icloud", "nextcloud", "radicale", "events", "schedule"],
    kind: "api",
    icon: "calendar",
    defaultName: "caldav_calendar",
    nameHint: "iCloud calendar",
    wizard: true,
    // No `credentialService`: latchkey keys a CalDAV login by the
    // server's host, and a host it does not ship needs registering
    // first, with an app password rather than a browser login — which
    // the Connect flow cannot do. The help text says how.
    canProbe: true,
    before: {
      terminalSignIn: true,
      text: "The sign-in for this server is set up in a terminal, with latchkey:",
      needs: [
        "`latchkey services register` a service for this host.",
        '`latchkey auth set <service> -u "you@example.com:<app password>"`',
      ],
    },
    sections: [
      { heading: "Server address", fields: ["caldav.server_url"] },
      {
        heading: "Which calendars?",
        answers: [
          { label: "Every calendar" },
          { label: "Only the calendars I choose", fields: ["caldav.calendars"] },
        ],
      },
      {
        heading: "Which events?",
        answers: [
          { label: "All events" },
          { label: "Only events in a range of dates", fields: ["caldav.since", "caldav.until"] },
        ],
      },
    ],
    fields: [
      {
        kind: "text",
        required: true,
        target: "caldav.server_url",
        label: "Server address",
        help:
          "Where the server's CalDAV starts, e.g. https://caldav.icloud.com/. The host alone is" +
          " usually enough.",
      },
      {
        kind: "text",
        target: "latchkey_settings.account",
        label: "Latchkey account",
        help: "Which stored login to use, when more than one is stored for this host.",
      },
      {
        kind: "string_list",
        probe: "calendars",
        target: "caldav.calendars",
        label: "Calendars",
        help: "A calendar added later is downloaded whole.",
      },
      {
        kind: "date",
        target: "caldav.since",
        label: "First day",
        help:
          "Only events with some part in the range are copied, and a series keeps only its " +
          "changed dates inside it.",
      },
      {
        kind: "date",
        target: "caldav.until",
        label: "Last day",
        help: "The last day, included. Leave empty for no end.",
      },
    ],
  },
  {
    type: "calendar",
    variantKey: "calendly",
    method: "calendly",
    label: "Calendly",
    blurb: "Copy the meetings people book with you on Calendly, with their answers.",
    keywords: ["calendly", "calendar", "scheduling", "bookings", "meetings", "invitees"],
    kind: "api",
    icon: "calendar",
    defaultName: "calendly",
    nameHint: "Work Calendly",
    wizard: true,
    // latchkey's `calendly` takes only a pasted personal access token;
    // the wizard offers no browser sign-in because latchkey lists none.
    credentialService: "calendly",
    credentialPaste: {
      help:
        "A personal access token from Calendly: Integrations → API & Webhooks → " +
        "Personal Access Tokens. Give it the users:read and scheduled_events:read scopes.",
    },
    canProbe: true,
    sections: [
      {
        heading: "Which meetings?",
        answers: [
          { label: "All meetings" },
          {
            label: "Only meetings in a range of dates",
            fields: ["calendly.since", "calendly.until"],
          },
        ],
      },
    ],
    fields: [
      {
        kind: "text",
        latchkey: true,
        target: "latchkey_settings.account",
        label: "Calendly account",
        help: "The name the token is stored under in latchkey. Leave it empty if only one is stored.",
      },
      {
        kind: "date",
        target: "calendly.since",
        label: "First day",
        help: "Only meetings that start in the range are copied. One that leaves it is dropped.",
      },
      {
        kind: "date",
        target: "calendly.until",
        label: "Last day",
        help: "The last day, included. Leave empty for no end.",
      },
    ],
  },
  {
    type: "calendar",
    variantKey: "ics",
    label: "Calendar (.ics files)",
    blurb: "A folder of .ics exports, such as Google Takeout's Calendar folder.",
    keywords: ["calendar", "ics", "ical", "icalendar", "takeout", "export", "events"],
    kind: "export",
    icon: "calendar",
    defaultName: "ics_calendar",
    nameHint: "Old calendar export",
    wizard: true,
    sections: [{ heading: "Calendar folder", fields: ["ics.path"] }],
    fields: [
      {
        kind: "path",
        picks: "dir",
        pickTitle: "Choose the folder of .ics files",
        required: true,
        target: "ics.path",
        label: "Calendar folder",
        help:
          "A folder of .ics files, one per calendar: the Calendar folder from a Google Takeout," +
          " say. Each file is the whole of its calendar: an event a re-read file no longer " +
          "holds is dropped from the copy.",
      },
    ],
  },
  {
    type: "google_drive",
    method: "api",
    label: "Google Drive",
    blurb: "Copy the Docs, Sheets and Slides on a Google account.",
    keywords: ["google", "drive", "docs", "sheets", "slides", "documents", "spreadsheets"],
    kind: "api",
    icon: "google_drive",
    defaultName: "google_drive",
    nameHint: "Work Drive",
    wizard: true,
    intro:
      "Each Doc, Sheet and Slides deck becomes a document you can read and search, " +
      "its comments beside the text.",
    credentialService: "google-drive",
    credentialAlso: [
      { service: "google-docs", label: "Google Docs" },
      { service: "google-sheets", label: "Google Sheets" },
      { service: "google-slides", label: "Google Slides" },
    ],
    sections: [
      {
        heading: "Which files?",
        answers: [
          {
            label: "Every file the account can open",
            help: "Files shared with it included.",
            sets: { "api.owned_only": false },
          },
          { label: "Only the files it owns", sets: { "api.owned_only": true } },
          // No `sets`: a list of files wins over `owned_only` and
          // `kinds` in the downloader, so a config holding both is
          // this answer.
          { label: "Only the files I choose", fields: ["api.file_ids"] },
        ],
      },
    ],
    fields: [
      {
        kind: "text",
        latchkey: true,
        target: "latchkey_settings.account",
        label: "Google account",
        help:
          "Which stored Google login to copy. Leave it empty if only one is stored. " +
          "It has to be signed in to Drive, Docs, Sheets and Slides alike.",
      },
      { kind: "bool", target: "api.owned_only", label: "Only files the account owns" },
      {
        kind: "string_list",
        target: "api.file_ids",
        label: "Files",
        help: "A link to each, as the address bar shows it, or its id.",
      },
      {
        kind: "string_list",
        target: "api.kinds",
        label: "Kinds of file",
        help:
          "Any of document, spreadsheet and presentation. Empty means all three. Ignored when " +
          "files are chosen by name.",
      },
      {
        kind: "string_list",
        target: "api.exports",
        label: "Converted copies",
        help:
          "Any of odf (.odt, .ods, .odp, which LibreOffice opens), ooxml (.docx, .xlsx, " +
          ".pptx) and pdf, kept beside Google's own JSON of each version. Each is a request, " +
          "and 1 to 4 MB a version for a Doc or a deck. Empty means none.",
      },
      {
        kind: "string_list",
        target: "api.revision_exports",
        label: "Converted copies of old versions",
        help:
          "The same formats, of every revision Drive lists for a Doc or a Sheet, fetched once " +
          "each: the only copy of a version from before the first sync. Decks get none. Empty " +
          "means none.",
      },
    ],
  },
  {
    type: "google_chat",
    method: "api",
    label: "Google Chat",
    blurb: "Copy the spaces, group chats and direct messages on a Google account.",
    keywords: ["google", "chat", "hangouts", "spaces", "dms", "messages", "workspace"],
    kind: "api",
    icon: "google_chat",
    defaultName: "google_chat",
    nameHint: "Work Chat",
    wizard: true,
    intro:
      "Each space becomes a document you can read and search. The sign-in only reads, and " +
      "later syncs read just what changed.",
    credentialService: "google-chat",
    canProbe: true,
    sections: [
      {
        heading: "Which spaces?",
        answers: [
          { label: "Every space, group chat and direct message I'm in" },
          { label: "Only the spaces I choose", fields: ["api.spaces"] },
        ],
      },
      {
        heading: "How far back?",
        answers: [
          { label: "Everything", help: "Google Chat hands over 100 messages at a time." },
          { label: "Only messages since a date I choose", fields: ["api.since"] },
        ],
      },
      { heading: "Files people shared", fields: ["api.media", "common.blob_size_limit_bytes"] },
    ],
    fields: [
      {
        kind: "text",
        latchkey: true,
        target: "latchkey_settings.account",
        label: "Google account",
        help: "Which stored Google login to copy. Leave it empty if only one is stored.",
      },
      {
        kind: "string_list",
        probe: "conversations",
        target: "api.spaces",
        label: "Spaces",
        help: "A space's name, or a link to it as the address bar shows it.",
      },
      {
        kind: "date",
        target: "api.since",
        label: "Start date",
        help: "Choosing an earlier date later brings in the older messages on the next sync.",
      },
      {
        kind: "bool",
        target: "api.media",
        label: "Download them",
        default: true,
        help: "Off keeps each file's name and details, without the file. A Drive file stays a link.",
      },
      {
        kind: "bytes",
        target: "common.blob_size_limit_bytes",
        requires: "api.media",
        label: "Skip files bigger than",
        default: 5_000_000,
        help: "Clear the number for no limit; raising it later brings in the files it skipped.",
      },
      {
        kind: "int",
        target: "api.refresh_every_minutes",
        label: "Read edits and deletions every (minutes)",
        help:
          "How long after a quiet space's edits, reactions and deletions were last read before " +
          "a sync reads them again. A space with a new message has them read on the same sync. " +
          "Empty is 360; 0 reads them every sync.",
      },
      {
        kind: "int",
        target: "api.list_every_hours",
        label: "List members every (hours)",
        help:
          "How long after a space's members were last listed before a sync lists them again. " +
          "Empty is 6; 0 lists them every sync.",
      },
    ],
  },
  // ── the `contacts` variants ───────────────────────────────────────
  //
  // Like `calendar`: one type, an entry per way in, keyed on its method
  // table, and a form for each, so no catch-all.
  {
    type: "contacts",
    variantKey: "google",
    method: "google",
    label: "Google Contacts",
    blurb: "Copy a Google account's contacts, labels and photos through Google's API.",
    keywords: ["google", "contacts", "gmail", "people", "address book", "labels"],
    kind: "api",
    icon: "google_contacts",
    defaultName: "google_contacts",
    nameHint: "Personal contacts",
    wizard: true,
    credentialService: "google-people",
    canProbe: true,
    mailboxNoun: "labels",
    sections: [
      {
        heading: "Which contacts?",
        answers: [
          { label: "Every contact" },
          { label: "Only the contacts with the labels I choose", fields: ["google.labels"] },
        ],
      },
    ],
    fields: [
      {
        kind: "text",
        latchkey: true,
        target: "latchkey_settings.account",
        label: "Google account",
        help:
          "Which stored Google login to copy. Leave it empty if only one is stored " +
          "for google-people.",
      },
      { kind: "string_list", probe: "labels", target: "google.labels", label: "Labels" },
    ],
  },
  {
    type: "contacts",
    variantKey: "fastmail",
    method: "fastmail",
    label: "Fastmail Contacts",
    blurb: "Copy a Fastmail account's address books over CardDAV.",
    keywords: ["fastmail", "contacts", "carddav", "vcard", "address book"],
    kind: "api",
    icon: "fastmail_contacts",
    defaultName: "fastmail_contacts",
    nameHint: "Personal contacts",
    wizard: true,
    // The app password Fastmail Calendar uses too: DAV refuses the OAuth
    // login the `fastmail` mail entry holds.
    credentialService: "fastmail-dav",
    credentialPaste: {
      help:
        "Your Fastmail address and an app password from app.fastmail.com → Settings → " +
        "Privacy & Security → Integrations → App passwords: Access “Contacts (CardDAV)”, " +
        "with Read-only access ticked. An API token won’t do: CardDAV refuses them.",
      accountSuffix: "contacts",
    },
    canProbe: true,
    sections: [
      {
        heading: "Which address books?",
        answers: [
          { label: "Every address book" },
          { label: "Only the address books I choose", fields: ["fastmail.addressbooks"] },
        ],
      },
    ],
    fields: [
      {
        kind: "text",
        latchkey: true,
        target: "latchkey_settings.account",
        label: "Fastmail account",
        help:
          "The name the app password is stored under in latchkey — “you@fastmail.com contacts”, " +
          "say. Leave it empty if only one is stored.",
      },
      {
        kind: "string_list",
        probe: "addressbooks",
        target: "fastmail.addressbooks",
        label: "Address books",
      },
    ],
  },
  {
    type: "contacts",
    variantKey: "carddav",
    label: "Contacts (CardDAV)",
    blurb: "Copy the address books on any CardDAV server: iCloud, Nextcloud, Radicale, ….",
    keywords: ["contacts", "carddav", "icloud", "nextcloud", "vcard", "address book"],
    kind: "api",
    icon: "contacts",
    defaultName: "contacts",
    nameHint: "Phone contacts",
    wizard: true,
    // No `credentialService`, for the reason CalDAV has none: latchkey
    // keys the login by the server's host, and registering one takes an
    // app password, which the Connect flow cannot do.
    canProbe: true,
    before: {
      terminalSignIn: true,
      text: "The sign-in for this server is set up in a terminal, with latchkey:",
      needs: [
        "`latchkey services register` a service for this host.",
        '`latchkey auth set <service> -u "you@example.com:<app password>"`',
      ],
    },
    sections: [
      { heading: "Server address", fields: ["carddav.server_url"] },
      {
        heading: "Which address books?",
        answers: [
          { label: "Every address book" },
          { label: "Only the address books I choose", fields: ["carddav.addressbooks"] },
        ],
      },
    ],
    fields: [
      {
        kind: "text",
        required: true,
        target: "carddav.server_url",
        label: "Server address",
        help:
          "Where the server's CardDAV starts, e.g. https://contacts.icloud.com/. The host alone" +
          " is usually enough.",
      },
      {
        kind: "text",
        target: "latchkey_settings.account",
        label: "Latchkey account",
        help: "Which stored login to use, when more than one is stored for this host.",
      },
      {
        kind: "string_list",
        probe: "addressbooks",
        target: "carddav.addressbooks",
        label: "Address books",
      },
    ],
  },
  {
    type: "contacts",
    variantKey: "vcf",
    label: "Contacts (.vcf files)",
    blurb: "A folder of .vcf exports, from Google Contacts, iCloud or a phone.",
    keywords: ["contacts", "vcf", "vcard", "export", "address book"],
    kind: "export",
    icon: "contacts",
    defaultName: "vcf-contacts",
    nameHint: "Old address book",
    wizard: true,
    sections: [{ heading: "Contacts folder", fields: ["vcf.path"] }],
    fields: [
      {
        kind: "path",
        picks: "dir",
        pickTitle: "Choose the folder of .vcf files",
        required: true,
        target: "vcf.path",
        label: "Contacts folder",
        help:
          "A folder of .vcf files, from Google Contacts, iCloud or a phone: ~/Downloads/contacts, say. Folders inside it " +
          "are read too. A file may hold one contact or a whole address book.",
      },
    ],
  },
  {
    type: "garmin",
    method: "api",
    label: "Garmin",
    blurb: "Weight, sleep, heart rate, activities and FIT files from Garmin Connect.",
    keywords: [
      "garmin",
      "connect",
      "watch",
      "forerunner",
      "fenix",
      "running",
      "weight",
      "sleep",
      "fitness",
    ],
    kind: "api",
    icon: "garmin",
    defaultName: "garmin",
    nameHint: "My Garmin",
    wizard: true,
    // From latchkey's Garmin plugin, which datalib ships and installs
    // on the first sign-in (datalib/backend/http/src/plugins.rs).
    credentialService: "garmin",
    credentialPaste: {
      help:
        "A folder holding oauth1_token.json, as garth or python-garminconnect write it. " +
        "latchkey keeps a copy; the folder is not read again.",
    },
    canProbe: true,
    sections: [
      {
        heading: "How far back?",
        answers: [
          { label: "One year before the first sync" },
          { label: "From a date I choose", fields: ["api.since"] },
        ],
      },
      {
        heading: "FIT files",
        fields: ["api.activity_files", "api.wellness_files"],
        advanced: true,
      },
    ],
    fields: [
      {
        kind: "date",
        target: "api.since",
        label: "First day",
        help: "Choose an earlier date later to bring in older data.",
      },
      {
        kind: "bool",
        target: "api.activity_files",
        label: "Keep each activity's original FIT file",
        default: true,
        help: "The complete record of a workout; the JSON summary is a projection of it.",
      },
      {
        kind: "bool",
        target: "api.wellness_files",
        label: "Keep each day's wellness FIT bundle",
        default: false,
        help:
          "All-day heart rate, stress, steps, body battery and sleep at sensor resolution, one " +
          "zip per day. The per-day metrics already carry the same series at chart resolution.",
      },
    ],
  },
  {
    type: "yolink",
    method: "api",
    label: "YoLink",
    blurb: "Per-device temperature, humidity and water history.",
    keywords: ["yolink", "sensor", "temperature", "iot", "yosmart"],
    kind: "api",
    icon: "yolink",
    defaultName: "yolink",
    nameHint: "House sensors",
    wizard: false,
  },

  {
    type: "claude",
    variantKey: "export",
    label: "Claude (export)",
    blurb: "Ingest an unpacked Claude data export already on disk.",
    keywords: ["claude", "anthropic", "export", "backup"],
    kind: "export",
    icon: "claude",
    defaultName: "claude-export",
    nameHint: "Claude export",
    wizard: true,
    sections: [
      { heading: "Export folder", fields: ["export.path"] },
      { heading: "Deleted chats", fields: ["when_deleted_upstream"] },
    ],
    fields: [
      {
        kind: "path",
        picks: "dir",
        pickTitle: "Choose the unpacked Claude export",
        required: true,
        target: "export.path",
        label: "Export folder",
        help:
          "The folder you unpacked the Claude export into: the one holding conversations.json, ~/Downloads/claude-export say. " +
          "The export is a complete snapshot: a conversation it no longer mentions is dropped " +
          "from the copy, unless you keep it below.",
      },
      {
        kind: "select",
        target: "when_deleted_upstream",
        label: "When a newer export leaves a chat out",
        default: "delete_local_copy",
        options: [
          { value: "delete_local_copy", label: "Delete my copy too" },
          { value: "keep_local_copy", label: "Keep my copy" },
        ],
        help:
          "Keep your copy if you mean to delete chats there for privacy and still have them " +
          "here. Check the copy before you delete anything: it can't be downloaded again.",
      },
    ],
  },
  {
    type: "chatgpt",
    variantKey: "export",
    label: "ChatGPT (export)",
    blurb: "Ingest a ChatGPT data export already on disk.",
    keywords: ["chatgpt", "openai", "gpt", "export", "backup"],
    kind: "export",
    icon: "chatgpt",
    defaultName: "chatgpt-export",
    nameHint: "ChatGPT export",
    wizard: true,
    sections: [
      { heading: "Export file", fields: ["export.path"] },
      { heading: "Deleted chats", fields: ["when_deleted_upstream"] },
    ],
    fields: [
      {
        kind: "path",
        picks: "file",
        pickTitle: "Choose the ChatGPT export .zip",
        extensions: ["zip"],
        required: true,
        target: "export.path",
        label: "Export file",
        help:
          "The .zip ChatGPT emailed you a link to, as it downloaded: ~/Downloads/chatgpt-export.zip " +
          "say. Ask for one in ChatGPT's Settings → Data controls → Export data. The folder you " +
          "unzipped it into works too; type its path. The export is a complete snapshot: a " +
          "conversation it no longer mentions is dropped from the copy, unless you keep it below.",
      },
      {
        kind: "select",
        target: "when_deleted_upstream",
        label: "When a newer export leaves a chat out",
        default: "delete_local_copy",
        options: [
          { value: "delete_local_copy", label: "Delete my copy too" },
          { value: "keep_local_copy", label: "Keep my copy" },
        ],
        help:
          "Keep your copy if you mean to delete chats there for privacy and still have them " +
          "here. Check the copy before you delete anything: it can't be downloaded again.",
      },
    ],
  },
  {
    type: "claude_code",
    // With nothing filled in the form still writes `sessions = {}`, which
    // is the standard store: every Claude Code on this machine keeps its
    // transcripts under ~/.claude/projects.
    method: "sessions",
    label: "Claude Code (Local)",
    blurb:
      "Copy your Claude Code sessions — terminal, desktop and IDE — from their store on this machine.",
    keywords: ["claude", "code", "anthropic", "agent", "sessions", "transcripts", "coding"],
    kind: "local",
    icon: "claude_code",
    defaultName: "claude-code",
    nameHint: "Claude Code on this Mac",
    wizard: true,
    sections: [
      {
        heading: "Sessions",
        help: "A session Claude Code later deletes stays in the copy.",
        answers: [
          { label: "The standard place on this computer", help: "~/.claude/projects" },
          { label: "Another folder", fields: ["sessions.path"] },
        ],
      },
    ],
    fields: [
      {
        kind: "path",
        picks: "dir",
        pickTitle: "Choose the Claude Code sessions folder",
        required: false,
        target: "sessions.path",
        label: "Sessions folder",
        help: "For a copy of that folder from another machine.",
      },
    ],
  },
  {
    type: "codex",
    // With nothing filled in the form still writes `sessions = {}`, which
    // is the standard home: Codex keeps its rollouts under ~/.codex.
    method: "sessions",
    label: "Codex (Local)",
    blurb: "Copy your Codex CLI sessions from their store on this machine.",
    keywords: ["codex", "openai", "agent", "sessions", "rollouts", "transcripts", "coding"],
    kind: "local",
    icon: "codex",
    defaultName: "codex",
    nameHint: "Codex on this Mac",
    wizard: true,
    sections: [
      {
        heading: "Sessions",
        help: "A thread Codex later deletes stays in the copy.",
        answers: [
          { label: "The standard place on this computer", help: "~/.codex" },
          { label: "Another folder", fields: ["sessions.path"] },
        ],
      },
    ],
    fields: [
      {
        kind: "path",
        picks: "dir",
        pickTitle: "Choose the Codex home folder",
        required: false,
        target: "sessions.path",
        label: "Codex home",
        help: "For a copy of that folder from another machine.",
      },
    ],
  },
  {
    type: "google_takeout",
    label: "Google Takeout",
    blurb: "Google Chat, Voice, Gemini, Keep, Maps and YouTube from an export.",
    keywords: [
      "google",
      "takeout",
      "chat",
      "voice",
      "youtube",
      "maps",
      "gemini",
      "keep",
      "tasks",
      "notebooklm",
      "meet",
    ],
    kind: "export",
    icon: "google_takeout",
    defaultName: "google-takeout",
    nameHint: "My Google Takeout",
    wizard: true,
    // Every feed starts ticked: an export holds what its owner asked
    // Google for, so reading all of it is what they expect. The provider
    // still defaults each feed off, so a config that names none reads
    // none (providers/google_takeout/INGEST.md).
    sections: [
      { heading: "Takeout folder", fields: ["export.path"] },
      {
        heading: "Conversations",
        fields: ["export.google_chat", "export.google_voice", "export.google_voice_include_spam"],
      },
      {
        heading: "Activity",
        fields: [
          "export.youtube_watch_history",
          "export.youtube_subscriptions",
          "export.maps_reviews",
          "export.maps_saved_places",
          "export.maps_photos",
          "export.gemini_apps",
          "export.my_activity",
          "export.play_store",
          "export.google_meet",
        ],
      },
      {
        heading: "Notes and tasks",
        fields: ["export.keep", "export.tasks", "export.notebooklm"],
      },
      {
        heading: "Lists, maps and books",
        fields: ["export.maps_saved_lists", "export.my_maps", "export.play_books"],
      },
      { heading: "Everything else", fields: ["export.other_files"] },
    ],
    fields: [
      {
        kind: "path",
        picks: "dir",
        pickTitle: "Choose your Google Takeout folder",
        required: true,
        target: "export.path",
        label: "Takeout folder",
        help:
          "The folder holding the export's .zip or .tgz files as Google sent them, every part, " +
          "or the unzipped Takeout folder holding Google Chat, Voice, YouTube and YouTube Music " +
          "and the rest. Gmail is not read here: its .mbox is an email source of its own.",
      },
      {
        kind: "bool",
        target: "export.google_chat",
        label: "Google Chat",
        default: true,
        help: "Direct messages and spaces, with their attachments.",
      },
      {
        kind: "bool",
        target: "export.google_voice",
        label: "Google Voice",
        default: true,
        help: "Texts, voicemails, calls and bills.",
      },
      {
        kind: "bool",
        target: "export.google_voice_include_spam",
        requires: "export.google_voice",
        label: "Include Voice spam",
        default: true,
        help: "Also reads Voice/Spam. Bulky, and rarely worth searching.",
      },
      {
        kind: "bool",
        target: "export.youtube_watch_history",
        label: "YouTube watch history",
        default: true,
      },
      {
        kind: "bool",
        target: "export.youtube_subscriptions",
        label: "YouTube subscriptions",
        default: true,
      },
      {
        kind: "bool",
        target: "export.maps_reviews",
        label: "Maps reviews",
        default: true,
      },
      {
        kind: "bool",
        target: "export.maps_saved_places",
        label: "Maps saved places",
        default: true,
      },
      {
        kind: "bool",
        target: "export.maps_photos",
        label: "Maps photos and videos",
        default: true,
      },
      {
        kind: "bool",
        target: "export.gemini_apps",
        label: "Gemini activity",
        default: true,
      },
      {
        kind: "bool",
        target: "export.maps_saved_lists",
        label: "Maps saved lists",
        default: true,
        help: "Your lists of places, with the notes you wrote on them.",
      },
      {
        kind: "bool",
        target: "export.my_maps",
        label: "My Maps",
        default: true,
        help: "The maps you drew: pins, lines and shapes, and what you wrote on them.",
      },
      {
        kind: "bool",
        target: "export.play_books",
        label: "Play Books notes and highlights",
        default: true,
        help: "What you highlighted, noted and bookmarked, a page per book.",
      },
      {
        kind: "bool",
        target: "export.keep",
        label: "Keep notes",
        default: true,
        help: "Your notes and checklists, with the pictures and recordings on them.",
      },
      {
        kind: "bool",
        target: "export.tasks",
        label: "Google Tasks",
        default: true,
        help: "Your task lists, with what is done and when it is due.",
      },
      {
        kind: "bool",
        target: "export.my_activity",
        label: "My Activity",
        default: true,
        help: "What Google logged you doing: searches, videos, files opened. A page per product.",
      },
      {
        kind: "bool",
        target: "export.notebooklm",
        label: "NotebookLM",
        default: true,
        help: "Your chats with each notebook, and which sources it has.",
      },
      {
        kind: "bool",
        target: "export.play_store",
        label: "Google Play",
        default: true,
        help: "The apps you installed, the ones in your library, and what you bought.",
      },
      {
        kind: "bool",
        target: "export.google_meet",
        label: "Google Meet",
        default: true,
        help: "The calls you were on, with when and how long.",
      },
      {
        kind: "bool",
        target: "export.other_files",
        label: "Keep every other file",
        default: true,
        help:
          "Copies the rest of the export as it is (Calendar, Contacts, Chrome, Timeline and so " +
          "on), so you can delete the download. Not Drive, Mail, Google Photos or videos you " +
          "uploaded to YouTube: keep those yourself.",
      },
    ],
  },
  {
    type: "facebook",
    label: "Facebook",
    blurb: "Posts, photo albums, comments, reactions and friends from a data export.",
    keywords: ["facebook", "meta", "export", "posts", "photos", "friends"],
    kind: "export",
    icon: "facebook",
    defaultName: "facebook",
    nameHint: "My Facebook",
    wizard: true,
    sections: [{ heading: "Export folder", fields: ["export.path"] }],
    fields: [
      {
        kind: "path",
        picks: "dir",
        pickTitle: "Choose your unpacked Facebook export folder",
        required: true,
        target: "export.path",
        label: "Export folder",
        help:
          'The unzipped "Download your information" export, requested in JSON format: the ' +
          "folder holding your_facebook_activity, connections and the rest. The HTML format is " +
          "not read.",
      },
    ],
  },
  {
    type: "linkedin",
    label: "LinkedIn",
    blurb: "Messages and connections from a data export.",
    keywords: ["linkedin", "export", "connections"],
    kind: "export",
    icon: "linkedin",
    defaultName: "linkedin",
    nameHint: "My LinkedIn",
    wizard: true,
    sections: [{ heading: "Export folder", fields: ["export.path"] }],
    fields: [
      {
        kind: "path",
        picks: "dir",
        pickTitle: "Choose your unzipped LinkedIn export folder",
        required: true,
        target: "export.path",
        label: "Export folder",
        help:
          'The unzipped "Download your data" export: the folder of CSV files, ~/Downloads/LinkedInDataExport say. Every CSV in' +
          " it is read.",
      },
    ],
  },
  {
    type: "signal",
    label: "Signal backups",
    blurb: "Decrypt and copy an Android Signal backup.",
    keywords: ["signal", "backup", "messages", "sms", "chat"],
    kind: "export",
    icon: "signal",
    defaultName: "signal",
    nameHint: "Signal on my phone",
    wizard: true,
    before: {
      text: "This reads a Signal backup from an Android phone. You need two things:",
      needs: [
        "The backup folder from the phone, copied to this computer.",
        "The backup passphrase Signal showed when backups were turned on.",
      ],
    },
    sections: [
      { heading: "Backup folder", fields: ["backup.path"] },
      { heading: "Passphrase", fields: ["backup.aep_env_var"] },
    ],
    fields: [
      {
        kind: "path",
        picks: "dir",
        pickTitle: "Choose your Signal backups folder",
        required: true,
        target: "backup.path",
        label: "Backup folder",
        help: "The folder holding your signal-backup-* files. Each one is kept as a version, so you can see what changed from one backup to the next.",
      },
      {
        kind: "text",
        target: "backup.aep_env_var",
        label: "Passphrase",
        envVar: { default: "SIGNAL_BACKUP_PASSPHRASE", holds: "passphrase" },
        help: "Name of the environment variable holding the passphrase, not the passphrase itself.",
      },
    ],
  },
  {
    type: "whatsapp",
    label: "WhatsApp backups",
    blurb: "Decrypt and copy an Android crypt15 backup.",
    keywords: ["whatsapp", "backup", "messages", "chat"],
    kind: "export",
    icon: "whatsapp",
    defaultName: "whatsapp",
    nameHint: "WhatsApp old phone",
    wizard: true,
    before: {
      text:
        "This reads a WhatsApp backup from an Android phone, protected with a 64-digit key " +
        "(not a password). You need two things:",
      needs: [
        "The WhatsApp folder from the phone, copied to this computer.",
        "The 64-digit key WhatsApp showed when the encrypted backup was turned on.",
      ],
    },
    sections: [
      { heading: "WhatsApp folder", fields: ["backup.path"] },
      { heading: "Backup key", fields: ["backup.key_env_var"] },
    ],
    fields: [
      {
        kind: "path",
        picks: "dir",
        pickTitle: "Choose your WhatsApp backup folder",
        required: true,
        target: "backup.path",
        label: "WhatsApp folder",
        help: "Choose the folder named WhatsApp: the one with Databases and Media inside it.",
      },
      {
        kind: "text",
        target: "backup.key_env_var",
        label: "Backup key",
        envVar: { default: "WHATSAPP_BACKUP_DECRYPTION_KEY", holds: "64-digit key" },
        help:
          "Name of the environment variable holding the hex-encoded 32-byte root key, not the " +
          "key itself.",
      },
    ],
  },
  {
    type: "sms_backup_restore",
    label: "SMS Backup & Restore",
    blurb: "Android SMS Backup & Restore XML exports.",
    keywords: ["sms", "mms", "calls", "android", "texts"],
    kind: "export",
    icon: "sms",
    defaultName: "sms",
    nameHint: "Texts and calls",
    wizard: true,
    sections: [{ heading: "Backup folder", fields: ["backup.path"] }],
    fields: [
      {
        kind: "path",
        picks: "dir",
        pickTitle: "Choose your SMS Backup & Restore folder",
        required: true,
        target: "backup.path",
        label: "Backup folder",
        help:
          "The folder the Android app SMS Backup & Restore writes its sms-*.xml and calls-*.xml" +
          " files to, copied off the phone: ~/Documents/SMSBackupRestore, say. The path of a single .xml file, typed in, works " +
          "too.",
      },
    ],
  },
  {
    type: "beeper",
    label: "Beeper (Local)",
    blurb:
      "Copy the chats Beeper keeps on this Mac, from every network it connects. Poorly " +
      "supported — expect rough edges.",
    keywords: ["beeper", "matrix", "chat", "signal", "whatsapp", "slack", "google chat"],
    kind: "local",
    icon: "beeper",
    defaultName: "beeper",
    nameHint: "Beeper on this Mac",
    wizard: true,
    intro:
      "Copies the chats the Beeper desktop app keeps on this Mac, for every network you " +
      "connected in it. Beeper keeps only what it has downloaded, which for most chats is " +
      "their latest messages, unless you have it download the older ones too.",
    sections: [
      { heading: "Beeper folder", fields: ["texts.path"] },
      {
        heading: "How far back?",
        answers: [
          {
            label: "What Beeper has downloaded",
            sets: { "texts.fetch_history": false },
          },
          {
            label: "Everything Beeper can download",
            help:
              "Each sync first scrolls every chat back to its start, so Beeper downloads its " +
              "older messages. Beeper limits how far back some networks go, such as Slack " +
              "channels. The first sync can take hours.",
            sets: { "texts.fetch_history": true },
            fields: ["texts.token_env_var"],
          },
        ],
      },
      {
        heading: "Which networks?",
        answers: [
          { label: "All of them" },
          { label: "Only the networks I choose", fields: ["networks"] },
        ],
      },
      { heading: "Photos and files", fields: ["texts.media"] },
    ],
    fields: [
      {
        kind: "path",
        // The folder, not `index.db`: a sync also reads each on-device
        // bridge's database and the cached files beside it.
        picks: "dir",
        pickTitle: "Choose your Beeper folder",
        startIn: "~/Library/Application Support/BeeperTexts",
        required: true,
        target: "texts.path",
        label: "Beeper folder",
        help: "The folder Beeper keeps its data in, ~/Library/Application Support/BeeperTexts.",
      },
      {
        kind: "string_list",
        phase: "render",
        target: "networks",
        label: "Networks",
        help:
          "signal, whatsapp, slack, googlechat, telegram, discord, instagram, facebook, " +
          "linkedin, twitter or sms. Every network is still copied; this picks what is shown.",
      },
      {
        kind: "bool",
        target: "texts.media",
        label: "Copy photos and files",
        default: true,
        help: "Only the ones Beeper has downloaded. Off, a message still says what was attached.",
      },
      {
        kind: "bool",
        target: "texts.fetch_history",
        label: "Fetch older messages",
        default: false,
        help:
          "Before copying index.db, page every chat back through the Beeper Client API " +
          "(GET /v1/chats/<chat>/messages) until Beeper has nothing older.",
      },
      {
        kind: "text",
        target: "texts.token_env_var",
        requires: "texts.fetch_history",
        label: "Beeper API token",
        envVar: { default: "BEEPER_API_TOKEN", holds: "token" },
        help:
          "Name of the environment variable holding the token, not the token itself. In " +
          "Beeper, open Settings, then Beeper Desktop API: turn on Allow connections and " +
          "create a token. Choose Never under Expires In, or syncs stop when it expires.",
      },
      {
        kind: "text",
        target: "texts.url",
        requires: "texts.fetch_history",
        label: "Beeper API address",
        help:
          "Where the Beeper Client API answers. Empty is the desktop app's, " +
          "http://127.0.0.1:23373; Beeper Server prints its own when it starts.",
      },
    ],
  },

  {
    type: "gpx",
    label: "GPS Tracks (Local)",
    blurb: "Find where you were and when, from a folder of GPX recordings.",
    keywords: ["gpx", "gps", "tracks", "routes", "waypoints", "hiking", "cycling", "location"],
    kind: "local",
    icon: "gpx",
    defaultName: "gpx",
    nameHint: "GPS tracks",
    wizard: true,
    sections: [
      { heading: "GPX folder", fields: ["fswalk.path"] },
      { heading: "Deleted files", fields: ["when_deleted_upstream"] },
    ],
    fields: [
      {
        kind: "path",
        picks: "dir",
        pickTitle: "Choose your folder of GPX files",
        required: true,
        target: "fswalk.path",
        label: "GPX folder",
        help:
          "Every .gpx file in this folder and the folders inside it. The files stay where they " +
          "are. Each recording and each waypoint can be searched, by name, place and time.",
      },
      {
        kind: "string_list",
        target: "ignore",
        label: "Ignore patterns",
        help:
          "Gitignore-shaped patterns, comma-separated (drafts/**, **/raw/**), on top of any " +
          ".gitignore in the tree.",
      },
      {
        kind: "bytes",
        target: "max_bytes",
        label: "Skip files larger than",
        help: "Empty is the 256 MiB default.",
      },
      {
        kind: "select",
        target: "when_deleted_upstream",
        label: "When a file is deleted from the folder",
        default: "delete_local_copy",
        options: [
          { value: "delete_local_copy", label: "Remove it here too" },
          { value: "keep_local_copy", label: "Keep it here, marked as deleted" },
        ],
        help:
          "Keeping it means Datalib stores a copy of every GPX file in the folder, so the ones you " +
          "delete can still be read here.",
      },
    ],
  },
  {
    type: "pdf",
    label: "PDFs (Local)",
    blurb: "Convert a directory tree of PDFs into searchable markdown.",
    keywords: ["pdf", "documents", "papers", "files"],
    kind: "local",
    icon: "pdf",
    defaultName: "pdfs",
    nameHint: "Papers and manuals",
    wizard: true,
    sections: [
      { heading: "PDF folder", fields: ["fswalk.path"] },
      { heading: "Deleted files", fields: ["when_deleted_upstream"] },
    ],
    fields: [
      {
        kind: "path",
        picks: "dir",
        pickTitle: "Choose the folder of PDFs to index",
        required: true,
        target: "fswalk.path",
        label: "PDF folder",
        help:
          "Every PDF in this folder and the folders inside it. The same file in two places " +
          "counts as one document. A scanned PDF with no text is recorded but not converted.",
      },
      {
        kind: "string_list",
        target: "ignore",
        label: "Ignore patterns",
        help:
          "Gitignore-shaped patterns, comma-separated (drafts/**, **/scans/**), on top of any " +
          ".gitignore in the tree.",
      },
      {
        kind: "bytes",
        target: "max_bytes",
        label: "Skip files larger than",
        help: "Empty is the 512 MiB default.",
      },
      {
        kind: "select",
        target: "when_deleted_upstream",
        label: "When a file is deleted from the folder",
        default: "delete_local_copy",
        options: [
          { value: "delete_local_copy", label: "Remove it here too" },
          { value: "keep_local_copy", label: "Keep it here, marked as deleted" },
        ],
        help:
          "Keeping it means Datalib stores a copy of every PDF in the folder, so the ones you " +
          "delete can still be read here.",
      },
    ],
  },
  {
    type: "markdown",
    label: "Markdown (Local)",
    blurb: "Make a folder of markdown notes searchable, such as an Obsidian vault.",
    keywords: ["markdown", "notes", "obsidian", "vault", "md", "zettelkasten", "files"],
    kind: "local",
    icon: "markdown",
    defaultName: "notes",
    nameHint: "My Obsidian vault",
    wizard: true,
    sections: [
      { heading: "Notes folder", fields: ["fswalk.path"] },
      { heading: "Deleted files", fields: ["when_deleted_upstream"] },
    ],
    fields: [
      {
        kind: "path",
        picks: "dir",
        pickTitle: "Choose the folder of notes to index",
        required: true,
        target: "fswalk.path",
        label: "Notes folder",
        help:
          "Every .md file in this folder and the folders inside it. Folders whose names " +
          "start with a dot, such as .obsidian and .trash, are skipped.",
      },
      {
        kind: "string_list",
        target: "ignore",
        label: "Ignore patterns",
        help:
          "Gitignore-shaped patterns, comma-separated (templates/**, **/archive/**), on top " +
          "of any .gitignore in the tree.",
      },
      {
        kind: "bytes",
        target: "max_bytes",
        label: "Skip files larger than",
        help: "Empty is the 16 MiB default.",
      },
      {
        kind: "select",
        target: "when_deleted_upstream",
        label: "When a file is deleted from the folder",
        default: "delete_local_copy",
        options: [
          { value: "delete_local_copy", label: "Remove it here too" },
          { value: "keep_local_copy", label: "Keep it here, marked as deleted" },
        ],
        help: "Datalib holds the text of every note already, so one you delete can still be read here.",
      },
    ],
  },
  {
    type: "file_inventory",
    label: "File inventory (Local)",
    blurb: "Keep a record of a directory tree — paths, sizes, content hashes.",
    keywords: ["files", "filesystem", "index", "inventory", "directory", "disk"],
    kind: "local",
    icon: "file_inventory",
    defaultName: "file_inventory",
    nameHint: "My home folder",
    wizard: true,
    sections: [
      { heading: "Folder", fields: ["fswalk.path"] },
      { heading: "Scan", fields: ["stamp"], advanced: true },
    ],
    fields: [
      {
        kind: "path",
        picks: "dir",
        pickTitle: "Choose the folder to index",
        required: true,
        target: "fswalk.path",
        label: "Folder",
        help:
          "Records the path, kind, size and content hash of everything in this folder and the " +
          "folders inside it. Files are not turned into pages: the Manage screen shows how " +
          "many this source holds.",
      },
      {
        kind: "bool",
        target: "stamp",
        label: "Write UUID breadcrumbs into the tree",
        default: false,
        help:
          "Off keeps the scan read-only. On writes a UUID into the .file_inventory.toml of any " +
          "directory that set stamp_me_with_uuid = true, so it keeps one identity across moves " +
          "and renames.",
      },
    ],
  },
  {
    type: "media",
    label: "Media (Local)",
    blurb: "Index a media tree — tags, EXIF, playlists, and a metadata-free content hash.",
    keywords: ["music", "photos", "video", "mp3", "jpeg", "raw", "dng", "playlists", "media"],
    kind: "local",
    icon: "media",
    defaultName: "media",
    nameHint: "Photos and music",
    wizard: true,
    // Download-only: media has no text to convert, so nothing is
    // rendered and no render step is declared.
    rendersDocuments: false,
    sections: [
      { heading: "Media folder", fields: ["fswalk.path"] },
      { heading: "Deleted files", fields: ["when_deleted_upstream"] },
      { heading: "Scan", fields: ["playlists", "skip_dataless"], advanced: true },
    ],
    fields: [
      {
        kind: "path",
        picks: "dir",
        pickTitle: "Choose your media folder",
        required: true,
        target: "fswalk.path",
        label: "Media folder",
        help:
          "Scanned for audio, images, video and .m3u playlists. Retagging a track or re-" +
          "rendering a preview does not make a file look new.",
      },
      {
        kind: "bool",
        target: "playlists",
        label: "Index .m3u playlists",
        default: true,
        help:
          "Records each playlist's entries in order, missing tracks included. Streaming .m3u8 " +
          "manifests are skipped.",
      },
      {
        kind: "bool",
        target: "skip_dataless",
        label: "Skip cloud placeholders",
        default: true,
        help:
          "Leaves Dropbox online-only and iCloud evicted files alone. Turn off only if the " +
          "filesystem reports no block counts.",
      },
      {
        kind: "select",
        target: "when_deleted_upstream",
        label: "When a file is deleted from the folder",
        default: "delete_local_copy",
        options: [
          { value: "delete_local_copy", label: "Remove it here too" },
          { value: "keep_local_copy", label: "Keep its record, marked as deleted" },
        ],
        help:
          "What is kept is its tags, sizes and hashes. Datalib never copies the music, pictures " +
          "or video, so the file itself is gone either way.",
      },
    ],
  },
  {
    type: "airvisual",
    method: "export",
    label: "IQAir AirVisual (Local)",
    blurb: "IQAir AirVisual Pros' own history, read off each unit's network share.",
    keywords: ["airvisual", "iqair", "air quality", "co2", "pm2.5", "sensor", "samba"],
    kind: "local",
    icon: "airvisual",
    defaultName: "airvisual",
    nameHint: "Air quality",
    // One `devices` entry per Pro, each with its own share path; the
    // wizard has no list field yet, so this one is written by hand
    // (see docs/user/config_examples/all_sources.toml).
    wizard: false,
  },
  {
    type: "lightroom",
    label: "Lightroom (Local)",
    blurb: "Copy a Lightroom Classic catalog, with full history.",
    keywords: ["lightroom", "photos", "adobe", "catalog", "sqlite", "images", "backup", "zip"],
    kind: "local",
    icon: "lightroom",
    defaultName: "lightroom",
    nameHint: "Lightroom catalog",
    wizard: true,
    applet: "photos",
    requiresOneOf: ["catalog.path", "backups.path"],
    intro:
      "Copies a Lightroom Classic catalog, with full history. Choose the catalog, the backups " +
      "folder, or both.",
    sections: [
      { heading: "Catalog file", fields: ["catalog.path"] },
      { heading: "Backups folder", fields: ["backups.path"] },
      { heading: "Catalog database", fields: ["skip_xmp", "snapshot", "gc"], advanced: true },
    ],
    fields: [
      {
        kind: "path",
        picks: "file",
        pickTitle: "Choose your Lightroom catalog",
        extensions: ["lrcat", "zip"],
        startIn: "~/Pictures/Lightroom",
        target: "catalog.path",
        label: "Catalog file",
        help:
          "A .lrcat catalog, or one of Lightroom's backup .zip files. Lightroom keeps it in " +
          "~/Pictures/Lightroom.",
      },
      {
        kind: "path",
        picks: "dir",
        pickTitle: "Choose your Lightroom backups folder",
        startIn: "~/Pictures/Lightroom",
        target: "backups.path",
        label: "Backups folder",
        help:
          "The folder Lightroom writes its backups into, by default a Backups folder beside the" +
          " catalog in ~/Pictures/Lightroom. Each backup becomes one point in the history, " +
          "dated when it was taken, so the history reaches back before your first sync.",
      },
      {
        kind: "bool",
        target: "skip_xmp",
        label: "Skip XMP packets and search indexes",
        default: false,
        help: "The bulkiest columns, wholly derived from columns that stay.",
      },
      {
        kind: "bool",
        target: "snapshot",
        label: "Snapshot before reading",
        default: true,
        help: "Takes a VACUUM INTO copy first. An open catalog can't then be read half-written.",
      },
      {
        kind: "bool",
        target: "gc",
        label: "Collect unreachable chunks each sync",
        default: false,
        help:
          "Much smaller store, history unaffected, but rewrites the whole chunk store every " +
          "sync.",
      },
    ],
  },
  {
    type: "apple_messages",
    label: "Apple Messages (Local)",
    blurb: "Copy the Messages app's own database, with full history.",
    keywords: ["apple", "messages", "imessage", "sms", "texts", "chat.db", "iphone"],
    kind: "local",
    icon: "apple_messages",
    defaultName: "apple-messages",
    nameHint: "Messages on this Mac",
    wizard: true,
    intro:
      "Copies your full Messages history from this Mac. Photos, videos and files in a " +
      "conversation are listed by name; the files themselves are not copied.",
    sections: [
      { heading: "Messages folder", fields: ["messages.path"] },
      { heading: "Messages database", fields: ["skip_churn", "snapshot", "gc"], advanced: true },
    ],
    fields: [
      {
        kind: "path",
        // Choosing the folder here is what grants the app access to it on
        // macOS (docs/dev/wizard_file_pickers.md) — the same wall Photos
        // sits behind. Not the file: picking chat.db grants that one file,
        // and the snapshot also reads chat.db-wal beside it.
        picks: "dir",
        pickTitle: "Choose your Messages folder",
        startIn: "~/Library/Messages",
        required: true,
        target: "messages.path",
        label: "Messages folder",
        guarded: "Let Datalib read your Messages folder",
        help:
          "The folder the Messages app keeps its database in, ~/Library/Messages. A copied " +
          "chat.db file, typed in, works too.",
      },
      {
        kind: "bool",
        target: "skip_churn",
        label: "Skip the app's counters and sync queues",
        default: true,
        help:
          "Messages rewrites these tables continuously; off, every sync commits even when " +
          "nobody messaged. No message data lives there.",
      },
      {
        kind: "bool",
        target: "snapshot",
        label: "Snapshot before reading",
        default: true,
        help:
          "Takes a VACUUM INTO copy first. Messages keeps the database open, so this is the " +
          "only consistent read.",
      },
      {
        kind: "bool",
        target: "gc",
        label: "Collect unreachable chunks each sync",
        default: false,
        help:
          "Much smaller store, history unaffected, but rewrites the whole chunk store every " +
          "sync.",
      },
    ],
  },
  {
    type: "apple_photos",
    label: "Apple Photos (Local)",
    blurb: "Copy an Apple Photos library's database, with full history.",
    keywords: ["apple", "photos", "photoslibrary", "iphone", "icloud", "sqlite", "images"],
    kind: "local",
    icon: "apple_photos",
    defaultName: "apple_photos",
    nameHint: "Photos library",
    wizard: true,
    applet: "photos",
    intro:
      "Copies the database inside your Photos library (database/Photos.sqlite), with full history.",
    sections: [
      { heading: "Photos library", fields: ["library.path"] },
      { heading: "Photos database", fields: ["skip_history", "snapshot", "gc"], advanced: true },
    ],
    fields: [
      {
        kind: "path",
        // A .photoslibrary is a package: the folder picker cannot select
        // it, and choosing it here is also what grants the app access to
        // it on macOS (docs/dev/wizard_file_pickers.md).
        picks: "file",
        pickTitle: "Choose your Photos library",
        extensions: ["photoslibrary"],
        startIn: "~/Pictures",
        required: true,
        target: "library.path",
        alsoRender: "library_path",
        label: "Photos library",
        guarded: "Let Datalib read your Photos library",
        help:
          "The library bundle, usually Photos Library.photoslibrary in ~/Pictures. Its " +
          "database/Photos.sqlite is what gets copied.",
      },
      {
        kind: "bool",
        target: "skip_history",
        label: "Skip Core Data's change log and daemon bookkeeping",
        default: true,
        help:
          "Photos writes these continuously; off, every sync commits even when no photo " +
          "changed. No photo data lives there.",
      },
      {
        kind: "bool",
        target: "snapshot",
        label: "Snapshot before reading",
        default: true,
        help:
          "Takes a VACUUM INTO copy first. Photos' daemons keep the library open, so this is " +
          "the only consistent read.",
      },
      {
        kind: "bool",
        target: "gc",
        label: "Collect unreachable chunks each sync",
        default: false,
        help:
          "Much smaller store, history unaffected, but rewrites the whole chunk store every " +
          "sync.",
      },
    ],
  },
  {
    type: "perseus",
    method: "github",
    label: "Perseus Digital Library",
    blurb: "Classical texts from the Perseus Digital Library.",
    keywords: ["perseus", "greek", "latin", "classics", "sample"],
    kind: "local",
    icon: "perseus",
    defaultName: "perseus",
    nameHint: "Greek and Latin texts",
    wizard: false,
  },
];

export const KIND_LABELS: Record<CatalogEntry["kind"], string> = {
  package: "From packages in this library",
  api: "Connected accounts",
  export: "Exports & backups",
  local: "On this computer",
};

/// A stable, unique key for an entry — what a `v-for` keys on and what
/// the picker's cursor compares.
export function entryKey(entry: CatalogEntry): string {
  return entry.variantKey ? `${entry.type}:${entry.variantKey}` : entry.type;
}

/// The entries the library's packages add, set from `GET /api/packages`
/// (`config/packages.ts`). Searched before the built-in ones, so a
/// package that reuses a built-in type is drawn by its own form.
const packageEntries = shallowRef<CatalogEntry[]>([]);

export function setPackageEntries(entries: CatalogEntry[]): void {
  packageEntries.value = entries;
}

/// The slots of every lock a package's steps hold, by lock name.
export function packageLockSlots(): Record<string, number> {
  return Object.assign({}, ...packageEntries.value.map((e) => e.package?.locks ?? {}));
}

function allEntries(): CatalogEntry[] {
  return packageEntries.value.length ? [...packageEntries.value, ...CATALOG] : CATALOG;
}

/// The first entry for a step type, ignoring variants.
export function catalogFor(type: string): CatalogEntry | undefined {
  return allEntries().find((e) => e.type === type);
}

/// The entry describing a step that already exists: its type, narrowed
/// by which variant its params say it is.
export function catalogForStep(
  type: string | null,
  params: Record<string, unknown>,
): CatalogEntry | undefined {
  if (!type) return undefined;
  const candidates = allEntries().filter((e) => e.type === type);
  return (
    candidates.find((e) => e.variantKey !== undefined && hasPath(params, e.variantKey)) ??
    candidates.find((e) => e.variantKey === undefined)
  );
}

/// Does a dotted path exist in a params tree? Presence, not truthiness:
/// `gmail = {}` selects the Gmail mode, and an empty table is a
/// perfectly ordinary way to write it by hand.
function hasPath(params: Record<string, unknown>, path: string): boolean {
  let cur: unknown = params;
  for (const seg of path.split(".")) {
    if (cur === null || typeof cur !== "object" || Array.isArray(cur)) return false;
    if (!(seg in (cur as Record<string, unknown>))) return false;
    cur = (cur as Record<string, unknown>)[seg];
  }
  return true;
}

/// Substring match over label, type and keywords. Deliberately not
/// fuzzy: with ~20 entries a fuzzy matcher mostly adds surprise.
export function filterCatalog(query: string): CatalogEntry[] {
  const q = query.trim().toLowerCase();
  if (!q) return allEntries();
  return allEntries().filter((e) =>
    [e.label, e.type, ...e.keywords].some((s) => s.toLowerCase().includes(q)),
  );
}
