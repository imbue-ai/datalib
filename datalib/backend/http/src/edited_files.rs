//! Someone edits a store that a step reads beside its inputs, a contact for
//! one: ask for a run of that step, which the runner now finds due. One
//! request at a time, so a stretch of edits is a run and then one more for
//! what came during it.

use std::path::{Path, PathBuf};

use anyhow::Result;
use datalib_supervisor_store::announce::Listener;
use datalib_supervisor_store::read_files::readers_to_run;
use datalib_supervisor_store::store::Store;
use tokio::sync::broadcast::{self, error::RecvError};

use crate::supervisor::SyncControl;
use crate::watch::{RootEvent, RootFrame, Table};

/// Who the runs list says asked.
const OPENED_BY: &str = "an edit";

pub fn watch(root: PathBuf, sync: SyncControl, mut rx: broadcast::Receiver<RootFrame>) {
    tokio::spawn(async move {
        while edited(&mut rx).await {
            if let Err(e) = run_readers(&root, &sync).await {
                tracing::error!("cannot run the steps that read what was edited: {e:#}");
            }
        }
    });
}

/// Resolves at the next edit; false once there will be none.
async fn edited(rx: &mut broadcast::Receiver<RootFrame>) -> bool {
    let curated = RootEvent::TableChanged {
        table: Table::Curated,
    };
    loop {
        match rx.recv().await {
            Ok(frame) if frame.event == curated => return true,
            Err(RecvError::Lagged(_)) => return true,
            Ok(_) => {}
            Err(RecvError::Closed) => return false,
        }
    }
}

async fn run_readers(root: &Path, sync: &SyncControl) -> Result<()> {
    let store = sync.supervisor_store().await?;
    let mut roots = readers_to_run(root, &store.load_state().await?);
    if roots.is_empty() {
        return Ok(());
    }
    let checked =
        datalib_step_graph::config_check::load_config(root).map_err(anyhow::Error::msg)?;
    roots.retain(|step| checked.graph.by_id.contains_key(step));
    if roots.is_empty() {
        return Ok(());
    }
    let mut listener = Listener::new(store, "the runs an edit asks for");
    let id = store.open_request(&roots, OPENED_BY).await?;
    tracing::info!(request = %id, steps = %roots.join(", "), "running the steps that read what was edited");
    until_closed(store, &id, &mut listener).await
}

async fn until_closed(store: &Store, id: &str, listener: &mut Listener) -> Result<()> {
    while store.request(id).await?.is_some_and(|r| r.closed.is_none()) {
        listener.next().await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, SystemTime};

    use datalib_supervisor_store::read_files::after_a_run;
    use datalib_supervisor_store::record::{LoopState, StepRow};
    use datalib_supervisor_store::store::{RequestOutcome, RequestRow};

    use super::*;

    const NOTES: &str = "datalib_curated/notes/notes.doltlite_db";

    /// The state a runner leaves once every step read `NOTES` as it is.
    fn read_now(root: &Path) -> LoopState {
        let later = SystemTime::now() + Duration::from_secs(60);
        let row = |turned_off_by: Option<&str>, reads: &[&str]| StepRow {
            succeeded: true,
            read_files: after_a_run(root, reads.iter().copied(), later),
            turned_off_by: turned_off_by.map(String::from),
            ..Default::default()
        };
        let steps = [
            ("g/reads", row(None, &[NOTES])),
            ("g/off", row(Some("ui"), &[NOTES])),
            ("g/gone_from_the_config", row(None, &[NOTES])),
            ("g/other", row(None, &[])),
        ];
        LoopState {
            steps: steps.map(|(id, row)| (id.to_string(), row)).into(),
        }
    }

    async fn until_open(store: &Store) -> RequestRow {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut listener = Listener::new(store, "test");
        loop {
            if let Some(open) = store.open_requests().await.unwrap().pop() {
                return open;
            }
            let heard = tokio::time::timeout_at(deadline, listener.next()).await;
            heard.expect("no request was opened");
        }
    }

    /// An edit to a store runs the steps that read it and are on. An edit
    /// they have read already, or to a store none reads, runs nothing.
    #[tokio::test]
    async fn an_edit_runs_the_steps_that_read_what_it_changed() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let steps = ["g/reads", "g/off", "g/other"]
            .map(|id| format!("[[steps]]\nid = \"{id}\"\ncommand = \"true\"\n"));
        std::fs::write(root.join("config.toml"), steps.join("\n")).unwrap();
        std::fs::create_dir_all(root.join(NOTES).parent().unwrap()).unwrap();
        let sync = SyncControl::new(Arc::new(root.to_path_buf()));
        // The runner's: the server's own hears nothing it announced itself.
        let store = &Store::open(root).await.unwrap();
        let (tx, rx) = broadcast::channel(16);
        watch(root.to_path_buf(), sync.clone(), rx);
        let edited = || {
            let table = Table::Curated;
            tx.send(RootFrame::from(RootEvent::TableChanged { table }))
                .unwrap()
        };

        let mut had = read_now(root);
        let none = LoopState::default();
        store.save_state(&none, &had).await.unwrap();
        for edit in ["one", "one, two"] {
            edited();
            std::fs::write(root.join(NOTES), edit).unwrap();
            edited();
            let open = until_open(store).await;
            assert_eq!(open.roots, ["g/reads"]);
            assert_eq!(open.opened_by, OPENED_BY);
            let read = read_now(root);
            store.save_state(&had, &read).await.unwrap();
            had = read;
            let done = RequestOutcome::Done;
            store.close_request(&open.id, done, None).await.unwrap();
        }
        assert_eq!(store.recent_requests(10).await.unwrap().len(), 2);
    }
}
