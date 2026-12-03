//! The Home store's one writer (`home/README.md`): the folders a person
//! made in the Library tree and the links in them, read by the tree route
//! (`library.rs`) and changed by `POST /library/folder`, `/link`,
//! `/rename`, `/move` and `/remove`, each one commit.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use datalib_home::{Entry, Refused, Store};
use serde::Deserialize;

use super::Index;

/// The store, opened at the first change — or at the first read, when an
/// earlier change made it — and held, with its writer lock, from then
/// on. Whether it is there is asked once, at startup: this applet is its
/// one writer, so nothing else makes it later.
#[derive(Clone)]
pub struct Home {
    path: Arc<PathBuf>,
    present_at_start: bool,
    store: Arc<tokio::sync::Mutex<Option<Store>>>,
}

impl Home {
    pub fn new(data_root: &Path) -> Self {
        let path = datalib_home::store_path(data_root);
        Home {
            present_at_start: path.exists(),
            path: Arc::new(path),
            store: Arc::default(),
        }
    }

    /// Runs `f` on the store, opening it if `create` or if it is already
    /// there; `None` when it is not and need not be.
    async fn with<T>(
        &self,
        create: bool,
        f: impl AsyncFnOnce(&Store) -> Result<T>,
    ) -> Result<Option<T>> {
        let mut held = self.store.lock().await;
        if held.is_none() {
            if !create && !self.present_at_start {
                return Ok(None);
            }
            let store = Store::open(&self.path)
                .await
                .with_context(|| format!("open {}", self.path.display()))?;
            *held = Some(store);
        }
        let store = held.as_ref().expect("opened above");
        f(store).await.map(Some)
    }

    /// What lies directly in `parent` (`None`: *Home*).
    pub async fn children(&self, parent: Option<&str>) -> Result<Vec<Entry>> {
        Ok(self
            .with(false, async |s| s.children(parent).await)
            .await?
            .unwrap_or_default())
    }

    pub async fn entry(&self, uuid: &str) -> Result<Option<Entry>> {
        Ok(self
            .with(false, async |s| s.entry(uuid).await)
            .await?
            .flatten())
    }

    /// The folders above `uuid`, nearest first (`Store::folders_above`).
    pub async fn folders_above(&self, uuid: &str) -> Result<Vec<String>> {
        Ok(self
            .with(false, async |s| s.folders_above(uuid).await)
            .await?
            .unwrap_or_default())
    }

    async fn change<T>(
        &self,
        f: impl AsyncFnOnce(&Store) -> Result<Result<T, Refused>>,
    ) -> Result<Result<T, Refused>> {
        Ok(self.with(true, f).await?.expect("a change opens the store"))
    }
}

/// An error is `{"error": …}`, as the gateway's own are.
type Refusal = (StatusCode, Json<serde_json::Value>);

fn answer<T>(
    done: Result<Result<T, Refused>>,
    ok: impl FnOnce(T) -> serde_json::Value,
) -> Result<Json<serde_json::Value>, Refusal> {
    match done {
        Ok(Ok(t)) => Ok(Json(ok(t))),
        Ok(Err(Refused(why))) => Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": why })),
        )),
        Err(e) => {
            tracing::error!(error = %format!("{e:#}"), "could not change Home");
            Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("could not change Home: {e:#}") })),
            ))
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FolderBody {
    /// The folder it goes in; absent or null for *Home* itself.
    #[serde(default)]
    parent: Option<String>,
    name: String,
}

/// `POST /library/folder`: `{parent?, name}` → `{uuid}`.
pub async fn folder(
    State(s): State<Index>,
    Json(b): Json<FolderBody>,
) -> Result<Json<serde_json::Value>, Refusal> {
    let parent = b.parent.as_deref();
    let done = s
        .home
        .change(async |st| st.make_folder(parent, &b.name).await)
        .await;
    answer(done, |uuid| serde_json::json!({ "uuid": uuid }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkBody {
    #[serde(default)]
    parent: Option<String>,
    /// The `datalib:` name it points at.
    target: String,
    /// What the target is called now, shown once it is gone.
    name: String,
}

/// `POST /library/link`: `{parent?, target, name}` → `{uuid}`.
pub async fn link(
    State(s): State<Index>,
    Json(b): Json<LinkBody>,
) -> Result<Json<serde_json::Value>, Refusal> {
    let parent = b.parent.as_deref();
    let done = s
        .home
        .change(async |st| st.make_link(parent, &b.target, &b.name).await)
        .await;
    answer(done, |uuid| serde_json::json!({ "uuid": uuid }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenameBody {
    uuid: String,
    name: String,
}

/// `POST /library/rename`: `{uuid, name}`.
pub async fn rename(
    State(s): State<Index>,
    Json(b): Json<RenameBody>,
) -> Result<Json<serde_json::Value>, Refusal> {
    let done = s
        .home
        .change(async |st| st.rename(&b.uuid, &b.name).await)
        .await;
    answer(done, |()| serde_json::json!({ "uuid": b.uuid }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MoveBody {
    uuid: String,
    #[serde(default)]
    parent: Option<String>,
}

/// `POST /library/move`: `{uuid, parent?}`.
pub async fn move_to(
    State(s): State<Index>,
    Json(b): Json<MoveBody>,
) -> Result<Json<serde_json::Value>, Refusal> {
    let parent = b.parent.as_deref();
    let done = s
        .home
        .change(async |st| st.move_to(&b.uuid, parent).await)
        .await;
    answer(done, |()| serde_json::json!({ "uuid": b.uuid }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoveBody {
    uuid: String,
}

/// `POST /library/remove`: `{uuid}` → `{removed}`, how many entries went.
pub async fn remove(
    State(s): State<Index>,
    Json(b): Json<RemoveBody>,
) -> Result<Json<serde_json::Value>, Refusal> {
    let done = s.home.change(async |st| st.remove(&b.uuid).await).await;
    answer(done, |n| serde_json::json!({ "removed": n }))
}
