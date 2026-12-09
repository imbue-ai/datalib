//! Whether the pinned embedding model is in place for a search by meaning.
//! The query embedder asks here before it loads the model, and loads
//! nothing until it is verified.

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
    /// still being fetched or could not be, fails the query.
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

    /// Verifies, and on a cold cache fetches, the embedding model on a
    /// thread of its own: a 300 MB download kept off the request path.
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
        if let Some(e) = failed {
            return Err(ModelsNotReady(failed_because(&e)).into());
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
            State::Provisioning => "the search model is still being fetched and verified (about \
                 300 MB the first time); searching by meaning starts once it is in place, and \
                 searching by words works now"
                .to_string(),
            State::Failed(e) => failed_because(e),
        };
        Err(ModelsNotReady(why).into())
    }
}

fn failed_because(e: &str) -> String {
    format!(
        "the search model could not be put in place, so nothing searches by meaning: {e}. \
         The next search tries again; `datalib-step pull-models` fetches it by hand"
    )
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
        let embedded = self
            .models_dir
            .clone()
            .map_err(anyhow::Error::msg)
            .and_then(|dir| ensure(&dir, EMBED_MODELS).map(|missing| (dir, missing)))
            .and_then(|(dir, missing)| {
                anyhow::ensure!(
                    missing.is_empty(),
                    "{} is not in {} and fetching is switched off ({})",
                    missing.join(", "),
                    dir.display(),
                    datalib_embedding_models::NO_FETCH_ENV
                );
                Ok(dir)
            });
        match embedded {
            Ok(dir) => self.set(State::Verified(dir)),
            Err(e) => {
                tracing::error!(
                    error = %format!("{e:#}"),
                    "could not provision the embedding model; nothing searches by meaning until it is in place"
                );
                self.set(State::Failed(format!("{e:#}")));
            }
        }
    }
}

/// Verifies `models` in `dir`, fetching what is not there if fetching is
/// on, and answers the ones still not there.
fn ensure<'a>(
    dir: &Path,
    models: &[datalib_runtime::models::PinnedModel<'a>],
) -> Result<Vec<&'a str>> {
    let outcomes = datalib_embedding_models::ensure_models(
        datalib_embedding_models::HUGGINGFACE,
        dir,
        models,
        datalib_embedding_models::Fetch::from_env(),
    )?;
    Ok(datalib_embedding_models::missing(models, &outcomes))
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

    /// A search while the models are still downloading must not load an
    /// unverified copy: until they are verified the gate answers no
    /// directory at all.
    #[test]
    fn no_directory_while_the_models_are_being_provisioned() {
        let gate = ModelGate::new(Path::new("/nonexistent"), Ok("/nonexistent/models".into()));
        *gate.0.lock() = State::Provisioning;
        assert!(not_ready(&gate).contains("still being fetched"));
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
