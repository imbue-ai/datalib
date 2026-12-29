//! Whether the pinned embedding model is in place for a search by meaning.
//! The query embedder asks here before it loads the model, and loads
//! nothing until it is verified. The applet never downloads it: the runner
//! does, before the first `embed` that makes vectors to search.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use anyhow::Result;
use datalib_runtime::models::EMBED_MODELS;

/// Where the pinned models are, once something has verified them. The
/// query embedder loads the model only with an answer.
pub(super) trait VerifiedModels: Send + Sync {
    /// The directory holding the verified models, waiting until
    /// `deadline` at most. An error, a [`ModelsNotReady`] when they are
    /// still being verified or are not there, fails the query.
    fn dir(&self, deadline: Instant) -> Result<PathBuf>;
}

/// The models a query needs are not verified yet: what a search says
/// instead of an answer by meaning.
#[derive(Debug)]
pub(super) struct ModelsNotReady(pub String);

impl std::fmt::Display for ModelsNotReady {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ModelsNotReady {}

#[derive(Clone)]
pub(super) struct ModelGate(Arc<Inner>);

struct Inner {
    root: PathBuf,
    /// Why there is none, when nothing names a models folder.
    models_dir: Result<PathBuf, String>,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Clone)]
enum State {
    /// Nothing has asked yet, or there was no index to provision for.
    Idle,
    Provisioning,
    Verified(PathBuf),
    Failed(String),
}

impl ModelGate {
    /// The gate for a search of `root`, whose models are in `models_dir`
    /// (`datalib_embedding_models::models_dir`). With no models folder, a
    /// search by meaning says why and a search by words still answers.
    pub(super) fn new(root: &Path, models_dir: Result<PathBuf>) -> Self {
        Self(Arc::new(Inner {
            root: root.to_path_buf(),
            models_dir: models_dir.map_err(|e| format!("{e:#}")),
            state: Mutex::new(State::Idle),
            changed: Condvar::new(),
        }))
    }

    /// Verifies the embedding model on a thread of its own: the first
    /// hash of 300 MB, kept off the request path.
    pub(super) fn warm(&self) {
        if self.claim() {
            let inner = self.0.clone();
            std::thread::spawn(move || inner.provision());
        }
    }

    /// Until the embedding model is in place or has failed. Nothing has
    /// to be under way: this returns at once when nothing is.
    pub(super) fn wait_while_provisioning(&self) {
        let state = self.0.lock();
        drop(
            self.0
                .changed
                .wait_while(state, |s| matches!(s, State::Provisioning))
                .unwrap_or_else(|e| e.into_inner()),
        );
    }

    /// The embedding model alone, on this thread: a one-off search waits
    /// for it here.
    pub(super) fn provision_now(&self) {
        if self.claim() {
            self.0.provision();
        }
    }

    /// Moves to `Provisioning` unless something already is, or the models
    /// are in: whether the caller is the one to provision.
    fn claim(&self) -> bool {
        let mut state = self.0.lock();
        match *state {
            State::Provisioning | State::Verified(_) => false,
            State::Idle | State::Failed(_) => {
                *state = State::Provisioning;
                true
            }
        }
    }
}

impl VerifiedModels for ModelGate {
    fn dir(&self, deadline: Instant) -> Result<PathBuf> {
        let failed = match &*self.0.lock() {
            State::Failed(e) => Some(e.clone()),
            _ => None,
        };
        // Asked first by a search, or again after a failure, which this
        // search reports while the next one sees how the new try went.
        if self.claim() {
            let inner = self.0.clone();
            std::thread::spawn(move || inner.provision());
        }
        if let Some(why) = failed {
            return Err(ModelsNotReady(why).into());
        }
        let state = self.0.lock();
        let (state, _) = self
            .0
            .changed
            .wait_timeout_while(
                state,
                deadline.saturating_duration_since(Instant::now()),
                |s| matches!(s, State::Provisioning),
            )
            .unwrap_or_else(|e| e.into_inner());
        let why = match &*state {
            State::Verified(dir) => return Ok(dir.clone()),
            State::Idle => "there is no search index to embed for yet".to_string(),
            State::Provisioning => "the search model is still being verified (a hash of about \
                 300 MB, once); searching by meaning starts once it is, and searching by words \
                 works now"
                .to_string(),
            State::Failed(why) => why.clone(),
        };
        Err(ModelsNotReady(why).into())
    }
}

/// What a search by meaning says when the model could not be read.
fn not_ready_because(e: &anyhow::Error) -> String {
    match e.downcast_ref::<datalib_embedding_models::NotInPlace>() {
        Some(not) => format!(
            "the search model is not on this machine yet ({} in {}). The next sync of a source \
             searched by meaning downloads it, and `datalib-step pull-models` downloads it by \
             hand; searching by words works now",
            not.files.join(", "),
            not.dir.display()
        ),
        None => format!(
            "the search model could not be read, so nothing searches by meaning: {e:#}. The \
             next search tries again"
        ),
    }
}

impl Inner {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set(&self, state: State) {
        *self.lock() = state;
        self.changed.notify_all();
    }

    fn provision(&self) {
        if !datalib_runtime::layout::grid_index_db(&self.root).exists() {
            tracing::info!("no grid index yet; nothing searches by meaning until the first sync");
            return self.set(State::Idle);
        }
        let found = self
            .models_dir
            .clone()
            .map_err(anyhow::Error::msg)
            .and_then(|dir| datalib_embedding_models::find(&dir, EMBED_MODELS).map(|_| dir));
        match found {
            Ok(dir) => self.set(State::Verified(dir)),
            Err(e) => {
                tracing::warn!(
                    error = %format!("{e:#}"),
                    "the embedding model is not in place; nothing searches by meaning until it is"
                );
                self.set(State::Failed(not_ready_because(&e)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn soon() -> Instant {
        Instant::now() + Duration::from_millis(50)
    }

    fn not_ready(gate: &ModelGate) -> String {
        let err = gate.dir(soon()).unwrap_err();
        assert!(err.downcast_ref::<ModelsNotReady>().is_some(), "{err:#}");
        format!("{err:#}")
    }

    /// A search while the models are still being verified must not load
    /// an unverified copy: until they are verified the gate answers no
    /// directory at all.
    #[test]
    fn no_directory_while_the_models_are_being_provisioned() {
        let gate = ModelGate::new(Path::new("/nonexistent"), Ok("/nonexistent/models".into()));
        *gate.0.lock() = State::Provisioning;
        assert!(not_ready(&gate).contains("still being verified"));
    }

    #[test]
    fn a_failed_provision_says_why_and_is_tried_again() {
        let gate = ModelGate::new(Path::new("/nonexistent"), Ok("/nonexistent/models".into()));
        *gate.0.lock() = State::Failed("the network is down".into());
        let why = not_ready(&gate);
        assert!(why.contains("the network is down"), "{why}");
        // The search that saw the failure started another try; the root
        // has no index, so that try finds nothing to provision.
        assert!(matches!(*gate.0.lock(), State::Idle | State::Provisioning));
    }

    /// A search waiting on a provision that finishes in time gets its
    /// answer rather than an error.
    #[test]
    fn a_search_waits_for_a_provision_that_finishes() {
        let gate = ModelGate::new(Path::new("/nonexistent"), Ok("/nonexistent/models".into()));
        *gate.0.lock() = State::Provisioning;
        let inner = gate.0.clone();
        std::thread::spawn(move || inner.set(State::Verified("/models".into())));
        let dir = gate.dir(Instant::now() + Duration::from_secs(30)).unwrap();
        assert_eq!(dir, Path::new("/models"));
    }

    /// A root with a search index but no model in the models folder, as a
    /// library copied from another machine is: the gate downloads
    /// nothing, and a search by meaning says the next sync downloads it.
    #[test]
    fn a_missing_model_is_not_downloaded_and_a_search_says_who_will() {
        let root = tempfile::tempdir().unwrap();
        let index = datalib_runtime::layout::grid_index_db(root.path());
        std::fs::create_dir_all(index.parent().unwrap()).unwrap();
        std::fs::write(&index, b"").unwrap();
        let models = root.path().join("models");
        let gate = ModelGate::new(root.path(), Ok(models.clone()));
        gate.provision_now();
        let why = not_ready(&gate);
        assert!(why.contains("not on this machine yet"), "{why}");
        assert!(why.contains("next sync"), "{why}");
        assert!(why.contains(EMBED_MODELS[0].file), "{why}");
        assert!(
            !models.exists(),
            "nothing written into {}",
            models.display()
        );
    }

    /// With nowhere to keep the models (no `HOME`, as under a Bazel
    /// genrule), the applet still starts and serves searches by words; a
    /// search by meaning says why it cannot answer.
    #[test]
    fn with_no_models_folder_a_search_by_meaning_says_why() {
        let root = tempfile::tempdir().unwrap();
        let index = datalib_runtime::layout::grid_index_db(root.path());
        std::fs::create_dir_all(index.parent().unwrap()).unwrap();
        std::fs::write(&index, b"").unwrap();
        let gate = ModelGate::new(
            root.path(),
            Err(anyhow::anyhow!("nowhere to keep the models")),
        );
        gate.provision_now();
        let why = not_ready(&gate);
        assert!(why.contains("nowhere to keep the models"), "{why}");
    }
}
