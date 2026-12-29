//! Which feed reads each file of the export, and a problem row for each
//! kind of file none does. With [`other_files`] on, what no feed keeps is
//! only what that one leaves to another source. What a feed that is off would read, or the
//! source leaves out on purpose, is said in the log.
//! Both name files by the shape of their path ([`shape_rel`]),
//! never by their names: in Takeout a name is often what the file says
//! (a note's title, a person, a phone number).

use std::collections::BTreeMap;

use datalib_etl::download_problems::SkippedRecord;
use datalib_etl_files::file_changes_scan;
use datalib_problems::{Problem, Reason, Severity};
use strum::VariantArray as _;

use super::export_records::ExportFeed;
use super::shape::shape_rel;
use super::{
    keep, maps_photos, maps_reviews, maps_saved_places, my_maps, notebooklm, other_files,
    play_books, saved_lists, youtube_subscriptions, youtube_watch_history, SyncFlags,
};

/// The `skipped:` part the rows are filed under, replaced whole each run
/// that reads the export.
pub const PART: &str = "unread_files";

/// The feed that reads the file at `rel` (under `Takeout/`), whether or
/// not it is on.
pub fn feed_of(rel: &str) -> Option<&'static str> {
    let parts: Vec<&str> = rel.split('/').collect();
    let under = |dir: &str| file_changes_scan::is_under(rel, dir);
    if rel == maps_reviews::FILE_REL {
        Some("maps_reviews")
    } else if rel == maps_saved_places::FILE_REL {
        Some("maps_saved_places")
    } else if under(maps_photos::DIR_REL) {
        Some("maps_photos")
    } else if rel == youtube_watch_history::FILE_REL {
        Some("youtube_watch_history")
    } else if rel == youtube_subscriptions::FILE_REL {
        Some("youtube_subscriptions")
    } else if matches!(
        parts.as_slice(),
        ["Google Chat", "Users", _, "user_info.json"]
    ) || matches!(parts.as_slice(), ["Google Chat", "Groups", _, _])
    {
        Some("google_chat")
    } else if under("My Activity/Gemini Apps") {
        Some("gemini_apps")
    } else if rel == "Voice/Bills.html" || under("Voice/Calls") || under("Voice/Greetings") {
        Some("google_voice")
    } else if under("Voice/Spam") {
        Some("google_voice_include_spam")
    } else if under(saved_lists::FEED.dir) && (saved_lists::FEED.reads)(rel) {
        Some(saved_lists::FEED.name)
    } else if under(my_maps::FEED.dir) && (my_maps::FEED.reads)(rel) {
        Some(my_maps::FEED.name)
    } else if under(play_books::FEED.dir) && (play_books::FEED.reads)(rel) {
        Some(play_books::FEED.name)
    } else {
        ExportFeed::VARIANTS
            .iter()
            .find(|feed| feed.reads(rel))
            .map(|feed| feed.as_str())
    }
}

fn is_on(sync: &SyncFlags, feed: &str) -> bool {
    match feed {
        "maps_reviews" => sync.maps_reviews,
        "maps_saved_places" => sync.maps_saved_places,
        "maps_photos" => sync.maps_photos,
        "youtube_watch_history" => sync.youtube_watch_history,
        "youtube_subscriptions" => sync.youtube_subscriptions,
        "google_chat" => sync.google_chat,
        "gemini_apps" => sync.gemini_apps,
        "google_voice" => sync.google_voice,
        "google_voice_include_spam" => sync.google_voice && sync.google_voice_include_spam,
        "maps_saved_lists" => sync.maps_saved_lists,
        "my_maps" => sync.my_maps,
        "play_books" => sync.play_books,
        _ => ExportFeed::parse(feed).is_some_and(|feed| feed.is_on(sync)),
    }
}

/// What the export holds that this source leaves out on purpose, and why:
/// another source reads it, or it is not something a person wrote.
fn left_out(rel: &str) -> Option<&'static str> {
    if rel == "archive_browser.html" {
        return Some("Takeout's own index of the export");
    }
    if rel == "Voice/Phones.vcf" {
        return Some("the account's own phone numbers");
    }
    if file_changes_scan::is_under(rel, play_books::FEED.dir) {
        return Some("the books themselves");
    }
    if notebooklm::is_source_text(rel) {
        return Some("the text of a notebook's sources");
    }
    if rel == "Keep/Labels.txt" {
        return Some("Keep's labels, which each note names its own of");
    }
    if file_changes_scan::is_under(rel, keep::FEED.dir) {
        return Some("a note's web page, or a file on a note, read with it");
    }
    let product = rel.split('/').next().unwrap_or("");
    Some(match product {
        "Mail" | "Gmail" => "email, which the email source reads",
        "Calendar" => "calendars, which the calendar source reads",
        "Drive" => "files, which the google_drive source reads",
        "Contacts" => "contacts, which the contacts source reads",
        "Chrome" => "browser history, bookmarks, settings and autofill",
        "Google Pay" | "Google Wallet" => "payments",
        "Fit" | "Fitbit" | "Google Health" => "health measurements",
        "Location History" | "Location History (Timeline)" | "Timeline" => "where the phone was",
        "Nest" | "Home App" => "home devices",
        "Pixel" => "the phone's diagnostics",
        "Google Account"
        | "Profile"
        | "Access Log Activity"
        | "Android Device Configuration Service" => "account settings",
        _ => return None,
    })
}

/// The files of an export that no feed that is on reads, one line for each
/// shape of path.
#[derive(Debug, Default)]
pub struct Unread {
    /// No feed reads these at all.
    pub by_no_feed: Vec<SkippedRecord>,
    /// A feed that is off reads them, or the source leaves them out.
    pub on_purpose: Vec<String>,
}

impl Unread {
    /// Logs what was left out on purpose and returns what is a problem.
    pub fn into_problems(self) -> Vec<SkippedRecord> {
        if !self.on_purpose.is_empty() {
            tracing::info!(
                event = "google_takeout_files_left_out",
                kinds = self.on_purpose.len(),
                left_out = self.on_purpose.join("; "),
                "files of the export not read, on purpose"
            );
        }
        self.by_no_feed
    }
}

pub fn unread<'a>(files: impl IntoIterator<Item = (&'a str, i64)>, sync: &SyncFlags) -> Unread {
    #[derive(Default)]
    struct Group {
        files: usize,
        bytes: i64,
    }
    let mut groups: BTreeMap<(String, Why), Group> = BTreeMap::new();
    for (rel, size) in files {
        if rel.split('/').any(|p| p.starts_with('.')) {
            continue;
        }
        if sync.other_files && other_files::keeps(rel) {
            continue;
        }
        let why = match feed_of(rel) {
            Some(feed) if is_on(sync, feed) => continue,
            Some(feed) => Why::Off(feed),
            None => match left_out(rel) {
                Some(why) => Why::LeftOut(why),
                None => Why::NoFeed,
            },
        };
        let g = groups.entry((shape_rel(rel), why)).or_default();
        g.files += 1;
        g.bytes += size.max(0);
    }
    let mut unread = Unread::default();
    for ((shape, why), g) in groups {
        let what = format!("{shape}: {} ({})", files_word(g.files), bytes_word(g.bytes));
        match why {
            Why::NoFeed => unread.by_no_feed.push(SkippedRecord {
                entry: shape,
                severity: Severity::Warning,
                problem: Problem::explained(
                    Reason::UncoveredType,
                    Some("file".to_string()),
                    &format!("{what} that no feed reads"),
                ),
            }),
            Why::Off(feed) => unread
                .on_purpose
                .push(format!("{what}, which the {feed} feed reads and is off")),
            Why::LeftOut(why) => unread.on_purpose.push(format!("{what}, {why}")),
        }
    }
    unread
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Why {
    NoFeed,
    Off(&'static str),
    LeftOut(&'static str),
}

fn files_word(n: usize) -> String {
    if n == 1 {
        "1 file".to_string()
    } else {
        format!("{n} files")
    }
}

fn bytes_word(b: i64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if b < 1000 {
        return format!("{b} bytes");
    }
    let mut v = b as f64;
    let mut unit = "bytes";
    for u in UNITS {
        if v < 1000.0 {
            break;
        }
        v /= 1000.0;
        unit = u;
    }
    format!("{v:.1} {unit}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_file_a_feed_reads_is_claimed() {
        for (rel, feed) in [
            (maps_reviews::FILE_REL, "maps_reviews"),
            ("Maps/Photos and videos/x.jpg", "maps_photos"),
            ("Google Chat/Groups/DM X/x.png", "google_chat"),
            ("Google Chat/Users/User 1/user_info.json", "google_chat"),
            ("My Activity/Gemini Apps/MyActivity.html", "gemini_apps"),
            (
                "Voice/Calls/x - Text - 2364-03-01T09_00_00Z.html",
                "google_voice",
            ),
            ("Voice/Spam/x.html", "google_voice_include_spam"),
            ("Keep/Away team.json", "keep"),
            ("My Activity/Search/MyActivity.html", "my_activity"),
        ] {
            assert_eq!(feed_of(rel), Some(feed), "{rel}");
        }
        assert_eq!(feed_of("Google Chat/Users/User 1/other.json"), None);
        assert_eq!(
            feed_of("YouTube and YouTube Music/history/search-history.html"),
            None
        );
    }

    /// A file no feed reads is a warning; one a feed that is off reads, or
    /// one left out on purpose, is only said in the log; a file read is
    /// nothing.
    #[test]
    fn only_a_file_no_feed_reads_is_a_problem() {
        let sync = SyncFlags {
            google_chat: true,
            ..SyncFlags::default()
        };
        let unread = unread(
            [
                ("Groups/Away team.json", 2_000),
                ("Groups/Shore leave.json", 1_000),
                ("Google Chat/Groups/DM X/messages.json", 10),
                ("Voice/Bills.html", 5),
                ("Chrome/History.json", 7),
                ("Groups/.DS_Store", 7),
            ],
            &sync,
        );
        assert_eq!(
            unread.on_purpose,
            [
                "Chrome/History.json: 1 file (7 bytes), browser history, bookmarks, settings \
                 and autofill",
                "Voice/Bills.html: 1 file (5 bytes), which the google_voice feed reads and is off",
            ]
        );
        let problems: Vec<_> = unread
            .by_no_feed
            .iter()
            .map(|r| (r.entry.as_str(), r.severity, r.problem.sample.as_str()))
            .collect();
        assert_eq!(
            problems,
            [(
                "Groups/<name>.json",
                Severity::Warning,
                "Groups/<name>.json: 2 files (3.0 KB) that no feed reads"
            )]
        );
    }
}
