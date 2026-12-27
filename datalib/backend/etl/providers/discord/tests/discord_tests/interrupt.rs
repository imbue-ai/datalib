//! A Discord download cut off at any request, then run again, ends with
//! the store an uninterrupted run leaves (`datalib_etl_test_support::interrupt`):
//! from an empty store, and from the store that run left against an
//! account that moved on.

use std::path::{Path, PathBuf};

use anyhow::Result;
use async_trait::async_trait;
use datalib_etl::control::DownloadControl;
use datalib_etl::stop::StopFlag;
use datalib_etl_discord::ingest::{self, db_path_for, RawDb};
use datalib_etl_discord_config::DiscordSync;
use datalib_etl_test_support::interrupt::{dump_tables, every_cut_resumes, run_whole, Rig};
use datalib_etl_web::playback;
use datalib_time::IsoOffsetTimestamp;

use crate::playback::{later, options, sync, TABLES};
use crate::world::{self, World};

struct Discord {
    playback: PathBuf,
    now: IsoOffsetTimestamp,
    /// A window that takes in every message re-reads whatever a cut lost,
    /// and so hides a claim written too early; `0` hides nothing.
    refresh_window_days: i64,
    earlier: Option<PathBuf>,
}

#[async_trait]
impl Rig for Discord {
    type Store = RawDb;

    fn earlier(&self) -> Option<&Path> {
        self.earlier.as_deref()
    }

    async fn open(&self, dir: &Path) -> Result<RawDb> {
        RawDb::open(&db_path_for(dir)).await
    }

    async fn download(&self, db: &RawDb, stop: StopFlag) -> Result<()> {
        let sync = DiscordSync {
            refresh_window_days: Some(self.refresh_window_days),
            ..sync()
        };
        let download = ingest::fetch(ingest::FetchOptions {
            control: DownloadControl {
                stop,
                ..Default::default()
            },
            ..options(db.clone(), sync, self.now.clone())
        });
        playback::scope(&self.playback, download).await.map(|_| ())
    }

    async fn contents(&self, db: &RawDb) -> Result<String> {
        dump_tables(db.pool(), TABLES).await
    }
}

async fn all_cuts(rig: &Discord, scratch: &Path) {
    every_cut_resumes(rig, scratch).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_sync_cut_off_at_any_request_resumes_to_the_same_store() {
    let d = tempfile::tempdir().unwrap();
    let rig = Discord {
        playback: World::before().tape(d.path(), "before"),
        now: world::now(),
        refresh_window_days: 0,
        earlier: None,
    };
    all_cuts(&rig, d.path()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_later_sync_cut_off_at_any_request_resumes_to_the_same_store() {
    let d = tempfile::tempdir().unwrap();
    let first = Discord {
        playback: World::before().tape(d.path(), "before"),
        now: world::now(),
        refresh_window_days: 0,
        earlier: None,
    };
    let earlier = d.path().join("earlier");
    run_whole(&first, &earlier).await.unwrap();

    for refresh_window_days in [0, 60] {
        let rig = Discord {
            playback: World::after().tape(d.path(), "after"),
            now: later(),
            refresh_window_days,
            earlier: Some(earlier.clone()),
        };
        let scratch = d.path().join(format!("window-{refresh_window_days}"));
        all_cuts(&rig, &scratch).await;
    }
}
