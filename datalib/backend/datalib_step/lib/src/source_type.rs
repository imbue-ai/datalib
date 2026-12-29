//! The source types `datalib-step` can run, as one enum.
//!
//! The wire spelling is what a `[[groups]]` entry's `type` names, so it
//! is fixed by the configs people have already written — `as_str` is
//! that contract, not a display convenience. A type names the thing
//! being mirrored, never the way it is reached: `claude`, whether the
//! data came over the API or out of an export; `contacts`, whether over
//! CardDAV or from `.vcf` files. Where the data comes from is a table
//! in the ingest step's params, named under the type — `api` is that
//! product's own API — and declared by each provider's config crate
//! (`IngestMethods`).
//!
//! The value of naming them here is that `datalib-step`'s `dispatch::plan`
//! matches on the enum: adding a variant without wiring it up is a
//! compile error, not a runtime "unknown source type", and the list a
//! bad type is reported against is derived from the same enum the
//! dispatcher walks.

use strum::VariantArray;

/// One source type. Named for the product a person recognizes, never
/// for the vendor behind it — see AGENTS.md's "Claude, not Anthropic".
/// Where a `datalib_nodes.provider` tag exists for a type, the two spell it
/// the same way.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantArray,
    strum::Display,
)]
#[strum(serialize_all = "snake_case")]
pub enum SourceType {
    /// IQAir's AirVisual monitors — the product, not the vendor, as
    /// `claude` is to Anthropic.
    Airvisual,
    /// Apple's Messages app, read from its own `chat.db`. `messages` alone
    /// would name the thing a dozen sources carry, so the vendor stays,
    /// as it does for `apple_photos`.
    AppleMessages,
    /// An Apple Photos library — the product's name is just "Photos",
    /// which next to `media` would name nothing; the vendor earns its
    /// place here the way it does in `google_takeout`.
    ApplePhotos,
    /// Baby Connect, the baby tracker, over the web app's own requests:
    /// every entry logged for each child.
    BabyConnect,
    Beeper,
    /// Calendars: Google's API, a CalDAV server (Fastmail, iCloud, …) or
    /// `.ics` files, one raw store.
    Calendar,
    Chatgpt,
    /// Claude.ai over the API, or an unpacked export; one raw store.
    Claude,
    /// Claude Code sessions, read off the store Claude Code keeps on
    /// this machine. Not a method of `claude`: a session and a
    /// claude.ai chat never overlap, so they share no store to dedupe in.
    ClaudeCode,
    /// Codex CLI sessions, read off the store Codex keeps on this
    /// machine. Its own type for the reason `claude_code` is: a Codex
    /// thread and a ChatGPT chat never overlap.
    Codex,
    /// Contacts from Google, over CardDAV, or from `.vcf` files. Served by the
    /// `contacts` provider crate (its config crate is still `contacts_config`).
    Contacts,
    /// Discord, over the API its own app uses, signed in as a person.
    Discord,
    Email,
    /// A "Download your information" export, unpacked. The JSON flavour;
    /// the HTML one is not read.
    Facebook,
    FileInventory,
    /// Garmin Connect, over the API the Connect phone app uses.
    Garmin,
    Github,
    Gitlab,
    /// Google Chat's spaces, group chats and direct messages, over its
    /// API, signed in through latchkey's `google-chat`.
    GoogleChat,
    /// Google Docs, Sheets and Slides, reached through the Drive API
    /// (docs/dev/plans/google_drive.md). Named for Drive because that is
    /// where a person finds them, and where the other kinds will come from.
    GoogleDrive,
    GoogleTakeout,
    /// A folder of GPX files on this machine: where a GPS recorder went, and
    /// the points a person named.
    Gpx,
    /// Granola's meeting notes, over the MCP server Granola runs for
    /// AI clients, signed in through latchkey's `granola-mcp`.
    Granola,
    Lightroom,
    /// A Linear workspace, over its GraphQL API. Download-only: the raw
    /// tables of Linear's objects are the mirror.
    Linear,
    Linkedin,
    /// A folder of markdown files on this machine: an Obsidian vault, a
    /// folder of notes. Named for the files, as `pdf` is.
    Markdown,
    Media,
    Notion,
    Pdf,
    Perseus,
    Signal,
    Slack,
    SmsBackupRestore,
    /// Todoist, over its API: projects, sections, tasks open and
    /// completed, and their comments.
    Todoist,
    Whatsapp,
    Yolink,
}

impl SourceType {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// `None` for a type this build has no provider for.
    pub fn parse(s: &str) -> Option<SourceType> {
        s.parse().ok()
    }

    /// Whether this type's downloader authenticates through latchkey,
    /// and so accepts a `latchkey_settings.account` naming which stored
    /// identity to mirror. Decides whether the multi-account note is
    /// appended to an auth hint; the schema itself is enforced by which
    /// provider config crates compose `LatchkeySettings` at all.
    pub const fn uses_latchkey_account(self) -> bool {
        matches!(
            self,
            SourceType::BabyConnect
                | SourceType::Calendar
                | SourceType::Contacts
                | SourceType::Chatgpt
                | SourceType::Claude
                | SourceType::Discord
                | SourceType::Email
                | SourceType::Garmin
                | SourceType::Github
                | SourceType::Gitlab
                | SourceType::GoogleChat
                | SourceType::GoogleDrive
                | SourceType::Granola
                | SourceType::Linear
                | SourceType::Notion
                | SourceType::Slack
                | SourceType::Todoist
        )
    }

    /// Whether this type's data is also time series, which its
    /// `render_time_series` step writes (`datalib-step`'s `time_series`).
    pub const fn renders_time_series(self) -> bool {
        matches!(
            self,
            SourceType::Garmin | SourceType::Yolink | SourceType::Airvisual
        )
    }

    /// Whether this type's events have occurrences, which its
    /// `render_occurrences` step lists (`datalib-step`'s `occurrences`).
    pub const fn renders_occurrences(self) -> bool {
        matches!(self, SourceType::Calendar)
    }

    /// The raw table whose rows are this source's items, for a type
    /// that renders no documents to count them in (`items::count`).
    /// `None` for a type whose documents count their own items.
    pub const fn item_table(self) -> Option<&'static str> {
        match self {
            SourceType::FileInventory => Some("files"),
            SourceType::Media => Some("media_files"),
            SourceType::Linear => Some("issues"),
            _ => None,
        }
    }

    /// Whether this type's raw store holds where each file is rather
    /// than its bytes, so its render reads the files themselves.
    pub const fn renders_files_where_they_lie(self) -> bool {
        matches!(self, SourceType::Pdf | SourceType::Gpx)
    }

    /// The known types, sorted, for an error message.
    pub fn known_list() -> String {
        let mut names: Vec<&str> = SourceType::VARIANTS.iter().map(|t| t.as_str()).collect();
        names.sort_unstable();
        names.join(", ")
    }

    /// Whether a spelling is one the configs written before the type
    /// named the thing mirrored used (`slack_api`, `claude_export`,
    /// `signal_backup`, `carddav`). Only for the error message: the
    /// rewrite itself is `datalib-migrate-config`'s, and is understood
    /// there alone.
    pub fn looks_retired(s: &str) -> bool {
        s == "carddav"
            || s == "claude_export"
            || s.strip_suffix("_api")
                .or_else(|| s.strip_suffix("_backup"))
                .is_some_and(|stem| SourceType::parse(stem).is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A type the row catalog does not know reaches the Manage screen
    /// and the grid as its bare type name with no mark, which is how
    /// `google_drive` first shipped.
    #[test]
    fn every_type_has_a_label_and_a_mark_in_the_row_catalog() {
        for &t in SourceType::VARIANTS {
            let shown =
                datalib_columns::source_catalog::source_type(t.as_str(), &serde_json::json!({}));
            assert!(
                shown.icon.is_some(),
                "{t} has no entry in datalib/backend/columns/src/source_catalog.rs: give it \
                 a label and an icon from datalib/ui/src/assets/"
            );
        }
    }

    #[test]
    fn every_type_round_trips_and_is_distinct() {
        let mut names: Vec<&str> = SourceType::VARIANTS.iter().map(|t| t.as_str()).collect();
        let n = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), n, "duplicate source-type spelling");
        for &t in SourceType::VARIANTS {
            assert_eq!(SourceType::parse(t.as_str()), Some(t));
        }
        assert_eq!(SourceType::parse("carrier_pigeon"), None);
    }

    /// The retired spellings are not types any more, and are recognised
    /// only so the refusal can name the migrator.
    #[test]
    fn retired_spellings_do_not_parse_but_are_recognised() {
        for old in [
            "slack_api",
            "chatgpt_api",
            "claude_api",
            "claude_export",
            "github_api",
            "gitlab_api",
            "notion_api",
            "signal_backup",
            "whatsapp_backup",
            "carddav",
        ] {
            assert_eq!(SourceType::parse(old), None, "{old}");
            assert!(SourceType::looks_retired(old), "{old}");
        }
        assert!(!SourceType::looks_retired("slack"));
        assert!(!SourceType::looks_retired("carrier_pigeon_api"));
        // `sms_backup_restore` is the app's own name, not a method suffix.
        assert!(!SourceType::looks_retired("sms_backup_restore"));
    }

    /// Where a `datalib_nodes.provider` tag exists for a type, the config
    /// word and the tag are the same word; a person reading either
    /// should not have to translate.
    #[test]
    fn type_spellings_agree_with_the_provider_tag() {
        use datalib_schema::providers::Provider;
        for &t in SourceType::VARIANTS {
            let tag = Provider::parse(t.as_str());
            let download_only = matches!(
                t,
                SourceType::FileInventory | SourceType::Linear | SourceType::Media
            );
            assert_eq!(
                tag.is_some(),
                !download_only,
                "{t}: a type that renders has a provider tag spelled the same way"
            );
        }
    }
}
