//! A Google Chat download cut off at any request, then run again, ends
//! with the store an uninterrupted run leaves (`datalib_etl_test_support::interrupt`):
//! from an empty store, and from the store that run left against an
//! account that moved on, its changes read from the feed.

use std::path::{Path, PathBuf};

use anyhow::Result;
use async_trait::async_trait;
use datalib_etl::control::DownloadControl;
use datalib_etl::stop::StopFlag;
use datalib_etl_google_chat::ingest::{self, db_path_for, RawDb};
use datalib_etl_google_chat_config::GoogleChatSync;
use datalib_etl_test_support::interrupt::{dump_tables, every_cut_resumes, run_whole, Rig};
use datalib_etl_web::playback;
use datalib_time::IsoOffsetTimestamp;

use crate::playback::{options, TABLES};
use crate::world::{self, World};

struct GoogleChat {
    playback: PathBuf,
    now: IsoOffsetTimestamp,
    earlier: Option<PathBuf>,
}

#[async_trait]
impl Rig for GoogleChat {
    type Store = RawDb;

    fn earlier(&self) -> Option<&Path> {
        self.earlier.as_deref()
    }

    async fn open(&self, dir: &Path) -> Result<RawDb> {
        RawDb::open(&db_path_for(dir)).await
    }

    async fn download(&self, db: &RawDb, stop: StopFlag) -> Result<()> {
        let download = ingest::fetch(ingest::FetchOptions {
            control: DownloadControl {
                stop,
                ..Default::default()
            },
            ..options(db.clone(), GoogleChatSync::default(), self.now.clone())
        });
        playback::scope(&self.playback, download).await.map(|_| ())
    }

    async fn contents(&self, db: &RawDb) -> Result<String> {
        dump_tables(db.pool(), TABLES).await
    }
}

async fn all_cuts(rig: &GoogleChat, scratch: &Path) {
    every_cut_resumes(rig, scratch).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_sync_cut_off_at_any_request_resumes_to_the_same_store() {
    let d = tempfile::tempdir().unwrap();
    let rig = GoogleChat {
        playback: World::before().tape(d.path(), "before"),
        now: world::now(),
        earlier: None,
    };
    all_cuts(&rig, d.path()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_later_sync_cut_off_at_any_request_resumes_to_the_same_store() {
    let d = tempfile::tempdir().unwrap();
    let first = GoogleChat {
        playback: World::before().tape(d.path(), "before"),
        now: world::now(),
        earlier: None,
    };
    let earlier = d.path().join("earlier");
    run_whole(&first, &earlier).await.unwrap();

    let rig = GoogleChat {
        playback: World::after().tape(d.path(), "after"),
        now: world::later(),
        earlier: Some(earlier),
    };
    all_cuts(&rig, &d.path().join("later")).await;
}
