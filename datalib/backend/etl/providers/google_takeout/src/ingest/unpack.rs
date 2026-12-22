//! A Takeout left as Google sent it: the `.zip` or `.tgz` parts of one
//! export in one folder. Only when the parts, or the feeds that are on,
//! changed since the last run that finished are the files those feeds read
//! unpacked into a temporary directory, walked like an unpacked export and
//! deleted. INGEST.md § "Zipped exports" has the rules.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use datalib_etl::stop::StopFlag;
use datalib_etl_files::archive;
use datalib_etl_files::file_changes_scan::{self, FileScanCursor, ScannedFile};

use super::{other_files, SyncFlags};

/// The parts each feed last finished reading, keyed `<feed>/<part file name>`.
pub const SCOPE: &str = "google_takeout/archives";

/// A feed, as far as unpacking goes: the switch that turns it on and the
/// folder under `Takeout/` it reads.
struct Feed {
    name: &'static str,
    on: fn(&SyncFlags) -> bool,
    dir: &'static str,
}

const FEEDS: &[Feed] = &[
    Feed {
        name: "maps_reviews",
        on: |s| s.maps_reviews,
        dir: "Maps (your places)",
    },
    Feed {
        name: "maps_saved_places",
        on: |s| s.maps_saved_places,
        dir: "Maps (your places)",
    },
    Feed {
        name: "maps_photos",
        on: |s| s.maps_photos,
        dir: super::maps_photos::DIR_REL,
    },
    Feed {
        name: "youtube_watch_history",
        on: |s| s.youtube_watch_history,
        dir: "YouTube and YouTube Music/history",
    },
    Feed {
        name: "youtube_subscriptions",
        on: |s| s.youtube_subscriptions,
        dir: "YouTube and YouTube Music/subscriptions",
    },
    Feed {
        name: "google_chat",
        on: |s| s.google_chat,
        dir: "Google Chat",
    },
    Feed {
        name: "gemini_apps",
        on: |s| s.gemini_apps,
        dir: "My Activity/Gemini Apps",
    },
    Feed {
        name: "google_voice",
        on: |s| s.google_voice,
        dir: "Voice",
    },
    Feed {
        name: "maps_saved_lists",
        on: |s| s.maps_saved_lists,
        dir: "Saved",
    },
    Feed {
        name: "my_maps",
        on: |s| s.my_maps,
        dir: "My Maps",
    },
    Feed {
        name: "play_books",
        on: |s| s.play_books,
        dir: "Google Play Books",
    },
    Feed {
        name: "keep",
        on: |s| s.keep,
        dir: super::keep::FEED.dir,
    },
    Feed {
        name: "tasks",
        on: |s| s.tasks,
        dir: super::tasks::FEED.dir,
    },
    Feed {
        name: "my_activity",
        on: |s| s.my_activity,
        dir: super::my_activity::FEED.dir,
    },
    Feed {
        name: "notebooklm",
        on: |s| s.notebooklm,
        dir: super::notebooklm::FEED.dir,
    },
    Feed {
        name: "play_store",
        on: |s| s.play_store,
        dir: super::play_store::FEED.dir,
    },
    Feed {
        name: "google_meet",
        on: |s| s.google_meet,
        dir: super::google_meet::FEED.dir,
    },
    Feed {
        name: "google_voice_include_spam",
        on: |s| s.google_voice && s.google_voice_include_spam,
        dir: "Voice/Spam",
    },
];

/// Every feed that is on, by name.
fn feeds_on(sync: &SyncFlags) -> impl Iterator<Item = &'static str> + '_ {
    FEEDS
        .iter()
        .filter(move |f| (f.on)(sync))
        .map(|f| f.name)
        .chain(sync.other_files.then_some(other_files::NAME))
}

/// Whether a feed that is on reads the file at `rel` (under `Takeout/`).
/// The deepest folder holding it decides, so `Voice/Spam` stays packed
/// while Voice is on and its spam is not.
/// The files kept whole are in no one folder.
pub fn admits(sync: &SyncFlags, rel: &str) -> bool {
    if sync.other_files && other_files::keeps(rel) {
        return true;
    }
    let holding: Vec<&Feed> = FEEDS
        .iter()
        .filter(|f| file_changes_scan::is_under(rel, f.dir))
        .collect();
    let Some(deepest) = holding.iter().map(|f| f.dir.len()).max() else {
        return false;
    };
    holding
        .iter()
        .any(|f| f.dir.len() == deepest && (f.on)(sync))
}

/// What a run that finishes stamps: each part, once per feed that is on.
pub fn stamps(sync: &SyncFlags, parts: &[ScannedFile]) -> Vec<ScannedFile> {
    feeds_on(sync)
        .flat_map(|feed| {
            parts.iter().map(move |p| ScannedFile {
                rel: format!("{feed}/{}", p.rel),
                ..p.clone()
            })
        })
        .collect()
}

/// Whether the feeds that are on last finished reading exactly these parts.
/// A feed turned off since does not count; one turned on has no stamps yet.
pub fn unchanged(sync: &SyncFlags, prev: &FileScanCursor, stamps: &[ScannedFile]) -> bool {
    let on: BTreeSet<&str> = feeds_on(sync).collect();
    let was: FileScanCursor = prev
        .iter()
        .filter(|(rel, _)| {
            rel.split_once('/')
                .is_some_and(|(feed, _)| on.contains(feed))
        })
        .map(|(rel, hash)| (rel.clone(), *hash))
        .collect();
    let now: FileScanCursor = stamps.iter().map(|s| (s.rel.clone(), s.blake3)).collect();
    was == now
}

/// Where an archive entry lands under the unpacked `Takeout/`, or `None`
/// for anything outside `Takeout/` or a name that climbs out of it.
pub fn entry_rel(name: &str) -> Option<String> {
    let rest = name
        .strip_prefix("./")
        .unwrap_or(name)
        .strip_prefix("Takeout/")?;
    archive::safe_rel(rest)
}

pub const STOPPED: &str = "stopped while unpacking the export; nothing was read";

/// What [`unpack`] did: how many files came out, and every file the
/// parts hold, under `Takeout/`, with its size.
#[derive(Debug, Default)]
pub struct Unpacked {
    pub files: usize,
    pub listed: Vec<(String, i64)>,
}

/// Unpack the files a feed that is on reads from `parts` into `dest`, the
/// `Takeout/` folder to walk.
pub fn unpack(
    parts: &[PathBuf],
    sync: &SyncFlags,
    dest: &Path,
    stop: &StopFlag,
) -> Result<Unpacked> {
    let mut out = Unpacker {
        sync,
        dest,
        stop,
        done: Unpacked::default(),
    };
    for part in parts {
        archive::for_each_entry(part, |e| out.entry(part, e.name, e.size, e.bytes))?;
    }
    Ok(out.done)
}

struct Unpacker<'a> {
    sync: &'a SyncFlags,
    dest: &'a Path,
    stop: &'a StopFlag,
    done: Unpacked,
}

impl Unpacker<'_> {
    fn entry(&mut self, part: &Path, name: &str, size: u64, bytes: &mut dyn Read) -> Result<()> {
        if self.stop.requested() {
            bail!(STOPPED);
        }
        let Some(rel) = entry_rel(name) else {
            return Ok(());
        };
        self.done
            .listed
            .push((rel.clone(), i64::try_from(size).unwrap_or(i64::MAX)));
        if !admits(self.sync, &rel) {
            return Ok(());
        }
        let path = self.dest.join(&rel);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        let mut out = File::create(&path).with_context(|| format!("create {}", path.display()))?;
        std::io::copy(bytes, &mut out)
            .with_context(|| format!("unpack {name} from {}", part.display()))?;
        self.done.files += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_entries_under_takeout_that_stay_inside_it_land() {
        assert_eq!(
            entry_rel("Takeout/Google Chat/Groups/x.json").as_deref(),
            Some("Google Chat/Groups/x.json")
        );
        assert_eq!(
            entry_rel("./Takeout/Voice/Bills.html").as_deref(),
            Some("Voice/Bills.html")
        );
        assert_eq!(entry_rel("Takeout/Voice/../../../escaped"), None);
        assert_eq!(entry_rel("Takeout//etc/passwd"), None);
        assert_eq!(entry_rel("Other/Voice/Bills.html"), None);
        assert_eq!(entry_rel("Takeout/"), None);
    }

    /// Every file a feed reads is unpacked when that feed is on, so a
    /// feed's folder renamed in one place and not the other fails here.
    #[test]
    fn each_feed_unpacks_the_files_it_reads() {
        let all = SyncFlags::all();
        for rel in [
            super::super::maps_reviews::FILE_REL,
            super::super::maps_saved_places::FILE_REL,
            &format!("{}/x.jpg", super::super::maps_photos::DIR_REL),
            super::super::youtube_watch_history::FILE_REL,
            super::super::youtube_subscriptions::FILE_REL,
            super::super::gemini_apps::FILE_REL,
            "Google Chat/Groups/DM X/messages.json",
            "Voice/Calls/x.html",
            "Voice/Spam/x.html",
            "Voice/Bills.html",
            "Keep/Away team.json",
            "Tasks/Tasks.json",
            "My Activity/Search/MyActivity.html",
            "NotebookLM/Warp theory/Warp theory metadata.json",
            "Google Play Store/Installs.json",
            "Google Meet/ConferenceHistory/conference_history_records.csv",
        ] {
            assert!(admits(&all, rel), "{rel}");
        }
        assert!(!admits(&all, "Drive/big.mp4"));
        assert!(!admits(&all, "YouTube and YouTube Music/videos/upload.mp4"));
        assert!(!admits(
            &SyncFlags::default(),
            "Google Chat/Groups/DM X/messages.json"
        ));
    }

    #[test]
    fn voice_spam_stays_packed_unless_it_is_asked_for() {
        let voice = SyncFlags {
            google_voice: true,
            ..SyncFlags::default()
        };
        assert!(admits(&voice, "Voice/Calls/x.html"));
        assert!(!admits(&voice, "Voice/Spam/x.html"));
    }

    fn part(rel: &str, byte: u8) -> ScannedFile {
        ScannedFile {
            path: PathBuf::from(rel),
            rel: rel.to_string(),
            size: 1,
            blake3: [byte; 32],
        }
    }

    fn cursor(stamps: &[ScannedFile]) -> FileScanCursor {
        stamps.iter().map(|s| (s.rel.clone(), s.blake3)).collect()
    }

    #[test]
    fn the_same_parts_and_feeds_are_unchanged() {
        let chat = SyncFlags {
            google_chat: true,
            ..SyncFlags::default()
        };
        let parts = [part("a.zip", 1), part("b.zip", 2)];
        let prev = cursor(&stamps(&chat, &parts));
        assert!(unchanged(&chat, &prev, &stamps(&chat, &parts)));

        let rewritten = [part("a.zip", 1), part("b.zip", 3)];
        assert!(!unchanged(&chat, &prev, &stamps(&chat, &rewritten)));
        let one_gone = [part("a.zip", 1)];
        assert!(!unchanged(&chat, &prev, &stamps(&chat, &one_gone)));

        let chat_and_voice = SyncFlags {
            google_voice: true,
            ..chat.clone()
        };
        assert!(
            !unchanged(&chat_and_voice, &prev, &stamps(&chat_and_voice, &parts)),
            "a feed turned on has not read these parts"
        );
        let prev_both = cursor(&stamps(&chat_and_voice, &parts));
        assert!(
            unchanged(&chat, &prev_both, &stamps(&chat, &parts)),
            "a feed turned off has nothing left to read"
        );
    }
}
