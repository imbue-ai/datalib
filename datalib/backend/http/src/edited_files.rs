//! Someone edits a store that a step reads beside its inputs, a contact for
//! one: ask for a run of that step. The runner decides whether it is due.
//! One request at a time, so a stretch of edits is a run and then one more
//! for what came during it.
//!
//! This looks at a file's size and time and never opens it: closing any
//! handle on a store drops the locks this process holds on it (fcntl(2)).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::Result;
use datalib_supervisor_store::announce::Listener;
use datalib_supervisor_store::record::LoopState;
use datalib_supervisor_store::store::Store;
use tokio::sync::broadcast::{self, error::RecvError};

use crate::supervisor::SyncControl;
use crate::watch::{RootEvent, RootFrame, Table};

/// Who the runs list says asked.
const OPENED_BY: &str = "an edit";

/// Each file as it was when a run was last asked for, by its path.
type Asked = BTreeMap<String, Option<(u64, SystemTime)>>;

pub fn watch(root: PathBuf, sync: SyncControl, mut rx: broadcast::Receiver<RootFrame>) {
    tokio::spawn(async move {
        let mut asked = Asked::new();
        while edited(&mut rx).await {
            if let Err(e) = run_readers(&root, &sync, &mut asked).await {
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

/// The steps that read a file touched since `asked`, but for the ones turned
/// off; `asked` is brought up to date.
fn readers_to_run(root: &Path, state: &LoopState, asked: &mut Asked) -> Vec<String> {
    let on = || {
        state
            .steps
            .iter()
            .filter(|(_, s)| s.turned_off_by.is_none())
    };
    let look = |path: &String| {
        let meta = std::fs::metadata(root.join(path)).ok()?;
        Some((meta.len(), meta.modified().ok()?))
    };
    let now: Asked = on()
        .flat_map(|(_, s)| s.read_files.keys())
        .map(|path| (path.clone(), look(path)))
        .collect();
    let touched = |path: &String| asked.get(path) != now.get(path);
    let readers = on().filter(|(_, s)| s.read_files.keys().any(touched));
    let readers = readers.map(|(id, _)| id.clone()).collect();
    *asked = now;
    readers
}

async fn run_readers(root: &Path, sync: &SyncControl, asked: &mut Asked) -> Result<()> {
    let store = sync.supervisor_store().await?;
    let mut roots = readers_to_run(root, &store.load_state().await?, asked);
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
    use std::time::Duration;

    use datalib_supervisor_store::record::StepRow;
    use datalib_supervisor_store::store::{RequestOutcome, RequestRow};

    use super::*;

    const NOTES: &str = "datalib_curated/notes/notes.doltlite_db";

    /// The state a runner leaves once every step has run.
    fn all_ran() -> LoopState {
        let row = |turned_off_by: Option<&str>, reads: &[&str]| StepRow {
            succeeded: true,
            read_files: reads.iter().map(|p| (p.to_string(), None)).collect(),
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

    #[test]
    fn only_a_touched_file_has_its_readers_run_and_once() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        std::fs::create_dir_all(root.join(NOTES).parent().unwrap()).unwrap();
        let (state, mut asked) = (all_ran(), Asked::new());
        let mut readers = || readers_to_run(root, &state, &mut asked);
        let both = ["g/gone_from_the_config", "g/reads"];
        assert_eq!(
            readers(),
            both,
            "it may have been edited before the server started"
        );
        assert!(readers().is_empty(), "an edit to a store none reads");
        std::fs::write(root.join(NOTES), "one").unwrap();
        assert_eq!(readers(), both);
        assert!(readers().is_empty());
    }

    /// Each edit asks for one run of the steps that read the store, are on
    /// and are still in the config.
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
        let none = LoopState::default();
        store.save_state(&none, &all_ran()).await.unwrap();
        let (tx, rx) = broadcast::channel(16);
        watch(root.to_path_buf(), sync.clone(), rx);
        for edit in ["one", "one, two"] {
            std::fs::write(root.join(NOTES), edit).unwrap();
            let table = Table::Curated;
            tx.send(RootFrame::from(RootEvent::TableChanged { table }))
                .unwrap();
            let open = until_open(store).await;
            assert_eq!(open.roots, ["g/reads"]);
            assert_eq!(open.opened_by, OPENED_BY);
            let done = RequestOutcome::Done;
            store.close_request(&open.id, done, None).await.unwrap();
        }
        assert_eq!(store.recent_requests(10).await.unwrap().len(), 2);
    }
}
