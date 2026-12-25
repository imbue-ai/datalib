//! Backend assembly: everything derived from a data root — the stores
//! this server owns, where the config lives, the supervisor loop, the
//! disk usage sampler — in one place, so every packaging boots
//! identically.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use datalib_core::app_store::AppStore;
use datalib_core::repo::DynAppRepo;

use crate::{
    allowed_hosts::AllowedHosts, auth::ApiToken, embed::FrameAncestors, read_only::ReadOnly,
    supervisor, usage, AppState,
};

/// Empties `system/tmp`, where the desktop app points a protected library's
/// `TMPDIR` (`datalib/tauri/src/protected.rs`). Call it holding the root's
/// lock, so no other server is using the folder. Nothing else would clear
/// it: macOS only clears its own temp dir. In any other library a
/// `system/tmp` is not ours.
pub fn clear_protected_temp(root: &Path) {
    if std::env::var_os(datalib_env::DATALIB_PROTECTED_LIBRARY).is_none() {
        return;
    }
    let temp = datalib_core::layout::system_dir(root).join("tmp");
    let Ok(entries) = std::fs::read_dir(&temp) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let removed = if entry.file_type().is_ok_and(|t| t.is_dir()) {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if let Err(e) = removed {
            tracing::warn!("could not clear {}: {e}", path.display());
        }
    }
}

/// Open the data root (creating it if absent) and assemble the served
/// [`AppState`]: the stores it owns, `<root>/config.toml`, and the
/// supervisor loop, spawned onto the
/// ambient tokio runtime — so this must be called from within one.
/// `binary_dir` goes first on every step's `PATH`, ahead of the config's
/// own `binary_dir`; `now`, when given, stands in for the clock in every
/// sync the loop runs (`--now`); `frame_ancestors` names who may frame the
/// app page (`crate::embed`), and `allowed_hosts` the `Host` names besides
/// loopback the server answers to (`crate::allowed_hosts`). Presentation
/// concerns (browser opening, telling a parent the URL) live in the
/// binary's main, not here.
pub async fn build_state(
    root: PathBuf,
    binary_dir: Option<PathBuf>,
    now: Option<String>,
    api_token: ApiToken,
    frame_ancestors: FrameAncestors,
    allowed_hosts: AllowedHosts,
    read_only: ReadOnly,
) -> anyhow::Result<AppState> {
    datalib_core::layout::create_data_root(&root)
        .map_err(|e| anyhow::anyhow!("create data root {}: {e}", root.display()))?;
    // A root this user cannot chmod (a share mounted for them) still opens.
    if let Err(e) = datalib_core::layout::restrict_data_root(&root) {
        tracing::warn!(
            "could not make {} readable by its owner only: {e}",
            root.display()
        );
    }
    let root = Arc::new(root);

    // Publish the token now that the root is on disk: anything running
    // as this user (an agent the UI handed a wayfinder to, a curl in a
    // terminal) reads it from here instead of scraping our stderr.
    api_token.write_token_file()?;
    crate::library_id::ensure(&root)?;

    // A root a newer line of datalib wrote is not opened at all: this
    // server then boots only to show the gate that says so, with a repo
    // that refuses every call, no loop and no sampler. Checked before
    // the app stores because opening them is the first write.
    let newer_root = datalib_store_meta::inspect_root(&root).await;
    if !newer_root.is_empty() {
        for n in &newer_root {
            tracing::error!("{n}");
        }
        let (root_tx, _) = tokio::sync::broadcast::channel(64);
        let echoes = crate::loop_guard::Echoes::default();
        crate::watch::spawn((*root).clone(), root_tx.clone(), echoes.clone());
        return Ok(AppState {
            root: root.clone(),
            app: Arc::new(NewerRootRepo(newer_root.clone())),
            sync: supervisor::SyncControl::new(root.clone()),
            root_tx,
            echoes,
            // No entries: nothing starts, and the unified_grid_and_search_index applet
            // never opens the index this build must not read as its own.
            applets: Arc::new(crate::applets::AppletRegistry::build(
                Vec::new(),
                (*root).clone(),
                None,
                read_only,
            )),
            api_token,
            frame_ancestors: frame_ancestors.clone(),
            allowed_hosts: allowed_hosts.clone(),
            read_only,
            usage: Arc::new(usage::UsageMonitor::new()),
            map_tiles: Default::default(),
            newer_root,
            shutting_down: Default::default(),
        });
    }

    tracing::info!(
        "stores: {}",
        datalib_core::layout::remote_media_db(&root).display(),
    );
    let app: DynAppRepo = Arc::new(
        AppStore::open(&root)
            .await
            .map_err(|e| anyhow::anyhow!("open the app stores under {}: {e}", root.display()))?,
    );

    let map_tiles = crate::map_tiles::MapTiles::open(&root).await;
    {
        let (map_tiles, root) = (map_tiles.clone(), root.clone());
        tokio::spawn(async move { map_tiles.bring_forward(&root).await });
    }

    // Before the loop, so its first read is of the current shape, and
    // before the watcher, whose first act opens the loop's store,
    // `system/supervisor.sqlite`: the moves carry its rows over only when
    // the file was there before this server started.
    let data_root = (*root).clone();
    let bin_override = binary_dir.clone();
    tokio::task::spawn_blocking(move || {
        crate::frontend::rekey_by_blake3(&data_root);
        crate::config_upgrade::upgrade_at_boot(&data_root);
        if let Ok(checked) = datalib_step_graph::config_check::load_config(&data_root) {
            crate::library_bin::bring_forward(&data_root, &checked, bin_override.as_deref());
        }
    })
    .await?;
    crate::config_upgrade::move_index_dir(&root).await;
    crate::config_upgrade::move_index_step_dir(&root).await;
    crate::config_upgrade::move_case_folders(&root).await;

    // Everything the UI shows that changes. One watcher per
    // process, rather than a timer per UI surface — see
    // `crate::watch`. Started before the loop so a sync that begins
    // during startup is already being reported on.
    let (root_tx, _) = tokio::sync::broadcast::channel(64);
    let echoes = crate::loop_guard::Echoes::default();
    let nudge = crate::watch::spawn((*root).clone(), root_tx.clone(), echoes.clone());
    {
        let (runs_store, nudge) = (datalib_runs::runs_path(&root), nudge.clone());
        datalib_runs::after_every_write(move |store| {
            if store == runs_store {
                nudge.the_run_store_moved();
            }
        });
    }
    crate::config_upgrade::watch((*root).clone(), root_tx.subscribe());

    let sync = supervisor::SyncControl::new(root.clone());
    // Made here, before the runner starts and before any handler reads
    // them: two processes making one of these files at once can leave
    // it unreadable.
    if let Err(e) = sync.supervisor_store().await {
        tracing::error!("supervisor: cannot open the request store: {e:#}");
    }
    if let Err(e) = datalib_runs::prepare_store(&root).await {
        tracing::error!("cannot make the run store: {e:#}");
    }
    tokio::spawn(supervisor::run(supervisor::HostConfig {
        control: sync.clone(),
        pipeline: crate::binaries::resolve_pipeline_bin(),
        binary_dir: binary_dir.clone(),
        now,
        stream: Some(root_tx.clone()),
        nudge: Some(nudge.clone()),
    }));

    crate::edited_files::watch((*root).clone(), sync.clone(), root_tx.subscribe());

    // Bytes on disk, over time: a walk of the root folded into a
    // snapshot the storage endpoint reads and appended to
    // `system/disk_stats.sqlite`. Driven by `root_tx` rather than a
    // timer of its own — a run in flight is exactly what that channel
    // is already reporting, and between runs the disk cannot have
    // moved. Spawned rather than awaited: the first walk of a large
    // root is slow, and a boot that waited for it would delay the whole
    // server for a number nothing needs yet.
    let monitor = Arc::new(usage::UsageMonitor::new());
    tokio::spawn(usage::run(
        monitor.clone(),
        app.clone(),
        root.clone(),
        root_tx.clone(),
        sync.clone(),
    ));
    tokio::spawn(crate::disk_free::run(
        monitor.clone(),
        app.clone(),
        root.clone(),
        root_tx.clone(),
    ));

    // Applet discovery execs one child per configured applet, and
    // `build_state` runs on the tokio runtime — so it goes to a
    // blocking thread rather than stalling the executor while a slow
    // binary starts. Config policy lives in `AppletRegistry`.
    let data_root = (*root).clone();
    let applets = tokio::task::spawn_blocking(move || {
        Arc::new(crate::applets::AppletRegistry::from_data_root(
            &data_root, binary_dir, read_only,
        ))
    })
    .await
    .map_err(|e| anyhow::anyhow!("applet discovery panicked: {e}"))?;
    // Hand edits reach the registry from here; saves reach it from the
    // handlers that make them. Requests only read it.
    crate::applets::watch_config(applets.clone(), root_tx.subscribe());
    applets.nudge_after_writes(nudge);

    Ok(AppState {
        root,
        app,
        sync,
        root_tx,
        echoes,
        applets,
        api_token,
        frame_ancestors,
        allowed_hosts,
        read_only,
        usage: monitor,
        map_tiles,
        newer_root: Vec::new(),
        shutting_down: Default::default(),
    })
}

/// The repo a refused root gets: every call fails with the refusal, so
/// a caller that reaches past the gate — a curl, an agent — is told why
/// rather than handed an empty answer.
struct NewerRootRepo(Vec<datalib_store_meta::NewerBuild>);

impl NewerRootRepo {
    fn refuse<T>(&self) -> Result<T, datalib_core::repo::RepoError> {
        Err(datalib_core::repo::RepoError::Internal(
            self.0
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        ))
    }
}

#[async_trait::async_trait]
impl datalib_core::repo::AppRepo for NewerRootRepo {
    async fn recent_disk_usage(
        &self,
        _limit: usize,
    ) -> Result<Vec<app_schema::disk_usage::DiskUsageRow>, datalib_core::repo::RepoError> {
        self.refuse()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use datalib_sql::test_sql;
    /// Regression guard for the web/Tauri drift this module exists to
    /// prevent: the state must open its stores at the layout helpers'
    /// paths, not some packaging-local filename at the root.
    #[tokio::test]
    async fn build_state_opens_the_layout_store_paths() {
        use datalib_core::layout;
        let root = tempfile::tempdir().unwrap();
        let token = ApiToken::from_value("boot-test-token", root.path());
        let state = build_state(
            root.path().to_path_buf(),
            None,
            None,
            token,
            Default::default(),
            Default::default(),
            Default::default(),
        )
        .await
        .unwrap();
        let p = layout::remote_media_db(root.path());
        assert!(p.is_file(), "expected {} to be created", p.display());
        assert_eq!(state.root.as_path(), root.path());
        assert!(state.newer_root.is_empty());
    }

    /// A root a newer datalib wrote still boots — to say so. The app
    /// stores are not opened (their meta is untouched), the repo refuses
    /// with the reason, and `GET /api/config` reports `app_ready: false`
    /// with the stores and both versions for the screen.
    #[tokio::test]
    async fn a_root_a_newer_build_wrote_boots_only_to_say_so() {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt;

        let root = tempfile::tempdir().unwrap();
        let token = ApiToken::from_value("boot-test-token", root.path());
        // A first boot writes the stores; a "newer release" then marks one.
        drop(
            build_state(
                root.path().to_path_buf(),
                None,
                None,
                token.clone(),
                Default::default(),
                Default::default(),
                Default::default(),
            )
            .await
            .unwrap(),
        );
        let remote_media = datalib_core::layout::remote_media_db(root.path());
        {
            let pool = datalib_core::store::open_pool(&remote_media).await.unwrap();
            test_sql!("UPDATE _datalib_meta SET value = '99.0.0' WHERE key = 'datalib_version'")
                .query()
                .execute(&pool)
                .await
                .unwrap();
            pool.close().await;
        }

        let state = build_state(
            root.path().to_path_buf(),
            None,
            None,
            token.clone(),
            Default::default(),
            Default::default(),
            Default::default(),
        )
        .await
        .expect("boots to show the gate");
        assert_eq!(state.newer_root.len(), 1);
        assert_eq!(state.newer_root[0].wrote, "99.0.0");
        let err = state
            .app
            .recent_disk_usage(1)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("written by Datalib 99.0.0"), "{err}");
        // Not opened: still says what the newer release wrote.
        let meta = datalib_store_meta::guard::read_at(&remote_media)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(meta.datalib_version, "99.0.0");

        let app = crate::router(state);
        let resp = app
            .oneshot(
                Request::get("/api/config")
                    .header("authorization", format!("Bearer {}", token.value()))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["app_ready"], false);
        assert_eq!(v["newer_root"]["stores"][0]["wrote"], "99.0.0");
        assert_eq!(
            v["newer_root"]["stores"][0]["store"],
            "system/remote_media.doltlite_db"
        );
        assert_eq!(
            v["newer_root"]["running"],
            datalib_runtime::build_id::DATALIB_VERSION
        );
    }

    /// The server does not touch the search indexes.
    #[tokio::test]
    async fn build_state_never_touches_the_index() {
        use datalib_core::layout;
        let root = tempfile::tempdir().unwrap();
        let token = ApiToken::from_value("no-index-token", root.path());
        build_state(
            root.path().to_path_buf(),
            None,
            None,
            token,
            Default::default(),
            Default::default(),
            Default::default(),
        )
        .await
        .unwrap();
        assert!(
            !layout::unified_grid_and_search_index_dir(root.path()).exists(),
            "booting the server created {}, which belongs to the applet",
            layout::unified_grid_and_search_index_dir(root.path()).display()
        );
    }

    /// What remote media a person let load is not inside the index tree,
    /// which a sync rebuilds: nothing regenerates it.
    #[tokio::test]
    async fn build_state_keeps_remote_media_out_of_the_cache() {
        use datalib_core::layout;
        let root = tempfile::tempdir().unwrap();
        let token = ApiToken::from_value("split-test-token", root.path());
        build_state(
            root.path().to_path_buf(),
            None,
            None,
            token,
            Default::default(),
            Default::default(),
            Default::default(),
        )
        .await
        .unwrap();

        let remote_media = layout::remote_media_db(root.path());
        let derived = layout::unified_grid_and_search_index_dir(root.path());
        assert!(
            !remote_media.starts_with(&derived),
            "{}",
            remote_media.display()
        );
    }

    /// The token has to reach disk during boot — it is how an agent
    /// (or a curl in a terminal) authenticates without scraping the
    /// server's stderr. A silently-missing file would look like a
    /// permissions problem much later, at the first 401.
    #[tokio::test]
    async fn build_state_publishes_the_api_token() {
        let root = tempfile::tempdir().unwrap();
        let token = ApiToken::from_value("published-token", root.path());
        let state = build_state(
            root.path().to_path_buf(),
            None,
            None,
            token,
            Default::default(),
            Default::default(),
            Default::default(),
        )
        .await
        .unwrap();
        let path = state.api_token.token_file();
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "published-token",
            "expected the token at {}",
            path.display()
        );
    }
}
