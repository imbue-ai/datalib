//! A Todoist download cut off at any request, then run again, ends with
//! the store an uninterrupted run leaves (`datalib_etl_test_support::interrupt`):
//! from an empty store, and from the store that run left against an
//! account that moved on.

use std::path::{Path, PathBuf};

use anyhow::Result;
use async_trait::async_trait;
use datalib_etl::control::DownloadControl;
use datalib_etl::stop::StopFlag;
use datalib_etl_test_support::interrupt::{dump_tables, every_cut_resumes, run_whole, Rig};
use datalib_etl_todoist::ingest::{self, db_path_for, RawDb};
use datalib_etl_web::playback;

use crate::playback::{options, TABLES};
use crate::tape::{self, Edition};
use datalib_sql::test_sql;

struct Todoist {
    playback: PathBuf,
    edition: Edition,
    earlier: Option<PathBuf>,
}

#[async_trait]
impl Rig for Todoist {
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
            ..options(db.clone(), self.edition)
        });
        playback::scope(&self.playback, download).await.map(|_| ())
    }

    async fn contents(&self, db: &RawDb) -> Result<String> {
        let mut out = dump_tables(db.pool(), TABLES).await?;
        let held: Vec<(String, Option<String>)> =
            test_sql!("SELECT id, held_version FROM completed_items_bookkeeping ORDER BY id")
                .query_as()
                .fetch_all(db.pool())
                .await?;
        for (id, version) in held {
            out.push_str(&format!("{id} @ {version:?}\n"));
        }
        Ok(out)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_sync_cut_off_at_any_request_resumes_to_the_same_store() {
    let d = tempfile::tempdir().unwrap();
    let rig = Todoist {
        playback: tape::tape(d.path(), Edition::Before),
        edition: Edition::Before,
        earlier: None,
    };
    every_cut_resumes(&rig, d.path()).await.unwrap();
}

/// From an empty store the token is always `*` and nothing is ever
/// changed; a download that stored the token ahead of what it covers
/// passes the test above and fails this one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_later_sync_cut_off_at_any_request_resumes_to_the_same_store() {
    let d = tempfile::tempdir().unwrap();
    let first = Todoist {
        playback: tape::tape(d.path(), Edition::Before),
        edition: Edition::Before,
        earlier: None,
    };
    let earlier = d.path().join("earlier");
    run_whole(&first, &earlier).await.unwrap();

    let rig = Todoist {
        playback: tape::tape(d.path(), Edition::After),
        edition: Edition::After,
        earlier: Some(earlier),
    };
    every_cut_resumes(&rig, d.path()).await.unwrap();
}
