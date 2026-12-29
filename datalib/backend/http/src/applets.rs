//! Applets: config-declared servers that contribute endpoints, and
//! that write their frontend components into the store.
//!
//! An applet is run **once**, as `<command> --socket <path> --frontend-dir
//! <root>/system/frontend/<id>`, its params in `DATALIB_DAG_PARAMS`, and
//! owes three things in that order: write its components, listen on the
//! unix socket at `<path>`, then print `DATALIB_APPLET_READY` to stdout.
//! The gateway waits for that line and only then scans the store, so **the
//! line is the signal that the write finished** — printing it first would
//! race the scan.
//!
//! The socket is a unix one, in a directory only this user can enter, so
//! an applet whose `network` is `"none"` can serve: it opens no internet
//! socket at all (`datalib_step_sandbox`). Each start gets a directory of
//! its own under `/tmp`, removed when the applet stops; a path under the
//! data root can be longer than the 104 bytes a socket's path may be.
//! On Windows, where tokio has no unix socket, the applet listens on a
//! loopback port instead and writes its address to the file at `<path>`;
//! [`connect`] reads it. The applet's secret is then what keeps another
//! local process out.
//!
//! Applets are started eagerly and kept running, because the write and the
//! serve are one invocation — a lazily started applet's components would only
//! exist once something had already opened a card that used them.
//!
//! This is not a component mechanism. Everything about components lives in
//! [`crate::frontend`], which knows nothing about applets; an applet's only
//! privilege is being called to write a directory, and the files it leaves
//! are scanned and served exactly like ones a person dropped in by hand.
//!
//! See `docs/dev/applets.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use datalib_config::AppletEntry;
use serde::Serialize;
use tokio::sync::broadcast;

use crate::read_only::ReadOnly;
use crate::watch::{RootEvent, RootFrame};

/// The applet's own id, as the gateway knows it. The reference applet
/// uses it to label its data; anything building an absolute URL should
/// prefer [`ENV_APPLET_BASE`].
pub const ENV_APPLET_ID: &str = datalib_env::DATALIB_APPLET_ID;

/// The prefix the gateway proxies to this applet (`/applet/<id>/`). An
/// applet that emits absolute URLs must build them from this rather
/// than assuming the mount layout.
pub const ENV_APPLET_BASE: &str = datalib_env::DATALIB_APPLET_BASE;

/// The file holding the secret an applet requires on every request, carried
/// in [`APPLET_SECRET_HEADER`]. The gateway mints one per process, keeps it
/// in [`secret_file`], names that to each applet in this variable, and sends
/// it on everything it forwards. Without it the applet's socket is a second
/// door to the data the gateway keeps behind the API token, open to any
/// process of the same user. The secret itself stays out of the applet's
/// environment:
/// `datalib_env::secret_file` says why.
pub const ENV_APPLET_SECRET_FILE: &str = datalib_env::DATALIB_APPLET_SECRET_FILE;
pub const APPLET_SECRET_HEADER: &str = datalib_env::APPLET_SECRET_HEADER;

fn secret_file(data_root: &Path) -> PathBuf {
    datalib_runtime::layout::system_dir(data_root).join("applet-secret")
}

/// The one line an applet prints to **stdout** once it has written its
/// components and listens on its socket: the readiness signal.
pub const APPLET_READY_LINE: &str = "DATALIB_APPLET_READY";

/// The gateway of a read-only library starts no applet whose ready line
/// does not end in this.
pub const READ_ONLY_WORD: &str = datalib_env::APPLET_READY_READ_ONLY;

/// What an applet printed when it listened on a TCP port, which the
/// gateway no longer reads. Seeing it fails the start at once, saying why,
/// rather than after the whole wait.
const RETIRED_PORT_LINE: &str = "DATALIB_APPLET_PORT=";

/// The directory each start's socket goes in: short, so the path fits.
#[cfg(unix)]
fn socket_parent() -> PathBuf {
    PathBuf::from("/tmp")
}

/// Windows: the file holding the applet's address, which has no length
/// limit, so the user's own temp directory.
#[cfg(windows)]
fn socket_parent() -> PathBuf {
    std::env::temp_dir()
}

/// How long an applet gets to write its components, listen, and say so.
pub const START_TIMEOUT: Duration = Duration::from_secs(20);

// Discovery

/// Split a `command` string into an argv the way the DAG runner does —
/// literally the same `shlex` call, so the two config entries cannot
/// drift apart on quoting.
fn split_command(id: &str, command: &str) -> anyhow::Result<Vec<String>> {
    let argv = shlex::split(command).ok_or_else(|| {
        anyhow::anyhow!("applet {id:?}: command {command:?} has unbalanced quoting")
    })?;
    if argv.is_empty() {
        anyhow::bail!("applet {id:?}: empty command");
    }
    Ok(argv)
}

/// `DATALIB_STEP_SANDBOX`, read once per process; the first read logs a
/// warning when it turns the holds off.
fn holds() -> Result<datalib_step_sandbox::Holds, String> {
    static HOLDS: std::sync::OnceLock<Result<datalib_step_sandbox::Holds, String>> =
        std::sync::OnceLock::new();
    HOLDS
        .get_or_init(|| {
            let holds = datalib_step_sandbox::Holds::from_env();
            if datalib_step_sandbox::Holds::turned_off_by_env() {
                tracing::warn!("{}", datalib_step_sandbox::Holds::OFF_NOTE);
            }
            holds
        })
        .clone()
}

/// The applet's command, and the sandbox hold to watch once it runs.
/// `socket_dir` is the folder its socket goes in, which it may write.
fn base_command(
    entry: &AppletEntry,
    data_root: &Path,
    binary_dir: Option<&Path>,
    socket_dir: &Path,
) -> anyhow::Result<(Command, datalib_step_sandbox::Hold)> {
    let argv = split_command(&entry.id, &entry.command)?;
    // A relative path with a `/` in it (a package's program) is relative
    // to the data root, as a step's is.
    let program = match Path::new(&argv[0]) {
        p if argv[0].contains('/') && p.is_relative() => data_root.join(p),
        p => p.to_path_buf(),
    };
    let holds = holds().map_err(|e| anyhow::anyhow!("start its sandbox: {e}"))?;
    let limits = datalib_step_sandbox::Limits {
        network: entry.network,
        writes: datalib_step_sandbox::Writes::for_library(
            data_root,
            datalib_step_sandbox::Held::Applet,
            entry.network,
            &[socket_dir.to_path_buf()],
        ),
    };
    let hold =
        datalib_step_sandbox::Hold::new(&limits, datalib_step_sandbox::Outer::from_env(), holds)
            .map_err(|e| anyhow::anyhow!("start its sandbox: {e}"))?;
    let (program, args) = hold.argv(program.into_os_string(), &argv[1..]);
    let mut cmd = Command::new(program);
    cmd.args(args);
    hold.apply(&mut cmd);
    cmd.current_dir(data_root);
    let library_bin = data_root.join(datalib_runtime::layout::BIN_DIR_REL);
    if let Some(path) = child_path(binary_dir, Some(library_bin))
        .map_err(|e| anyhow::anyhow!("applet {:?}: build child PATH: {e}", entry.id))?
    {
        cmd.env("PATH", path);
    }
    // `DATALIB_DAG_DATA_ROOT` is the step protocol's established
    // spelling for this value, and reusing it keeps one name for one
    // thing. The unprefixed `DATALIB_DATA_ROOT` is already taken: the
    // Tauri shell reads it as the user's chosen root, so an applet
    // under a Tauri-hosted gateway would see it set by two unrelated
    // mechanisms.
    cmd.env(datalib_step_protocol::env::DATALIB_DAG_DATA_ROOT, data_root);
    cmd.env(ENV_APPLET_ID, &entry.id);
    cmd.env(ENV_APPLET_BASE, format!("/applet/{}/", entry.id));
    cmd.env(ENV_APPLET_SECRET_FILE, secret_file(data_root));
    if let Some(models) = datalib_runtime::models::models_dir() {
        cmd.env(datalib_runtime::models::MODELS_DIR_ENV, models);
    }
    // Before the entry's own `env`, which may turn it back on.
    #[cfg(target_os = "macos")]
    cmd.env(datalib_env::MALLOC_LARGE_CACHE, "0");
    for (k, v) in &entry.env {
        cmd.env(k, v);
    }
    datalib_env::inherit_only(&mut cmd, datalib_env::Child::Applet, &[]);
    Ok((cmd, hold))
}

fn frontend_root(data_root: &Path) -> anyhow::Result<PathBuf> {
    let root = crate::frontend::frontend_dir(data_root);
    std::fs::create_dir_all(&root)
        .map_err(|e| anyhow::anyhow!("create {}: {e}", root.display()))?;
    // `user/` below is what a person or an agent wrote, so nothing here
    // may tell a backup to skip it.
    datalib_core::layout::unmark_cache(&root)
        .map_err(|e| anyhow::anyhow!("remove the cache tag in {}: {e}", root.display()))?;
    Ok(root)
}

fn prune_namespaces(root: &Path, keep: &BTreeSet<String>) {
    let Ok(rd) = std::fs::read_dir(root) else {
        return;
    };
    for ent in rd.flatten() {
        let path = ent.path();
        if !path.is_dir() {
            continue;
        }
        match path.file_name().and_then(|s| s.to_str()) {
            Some(datalib_config::RESERVED_APPLET_ID) | None => continue,
            Some(name) if keep.contains(name) => continue,
            Some(_) => {
                let _ = std::fs::remove_dir_all(&path);
            }
        }
    }
}

fn child_path(
    binary_dir: Option<&Path>,
    library_bin: Option<PathBuf>,
) -> Result<Option<std::ffi::OsString>, std::env::JoinPathsError> {
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Some(dir) = binary_dir {
        paths.push(dir.to_path_buf());
    }
    if let Some(dir) = library_bin {
        // Prepended even when the dir does not exist yet: an agent may
        // create it between runs, and a missing PATH entry is harmless.
        if Some(dir.as_path()) != binary_dir {
            paths.push(dir);
        }
    }
    let inherited = std::env::var_os("PATH");
    if paths.is_empty() && inherited.is_none() {
        return Ok(None);
    }
    if let Some(p) = &inherited {
        paths.extend(std::env::split_paths(p));
    }
    std::env::join_paths(paths).map(Some)
}

fn tail_lines(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}

// The registry

/// The one place a config change reaches the registry from outside a
/// request: the root watcher says `config.toml` moved, the registry
/// reconciles. A lagged receiver reloads too — a change may be in the
/// gap, and a reload of an unchanged file costs a `stat`. The receiver
/// counts the reloads finished, for a caller that has to know one was.
pub fn watch_config(
    registry: Arc<AppletRegistry>,
    mut rx: broadcast::Receiver<RootFrame>,
) -> tokio::sync::watch::Receiver<u64> {
    let (reloaded_tx, reloaded) = tokio::sync::watch::channel(0);
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(RootFrame {
                    event: RootEvent::ConfigChanged,
                    ..
                })
                | Err(broadcast::error::RecvError::Lagged(_)) => {
                    let registry = registry.clone();
                    let _ = tokio::task::spawn_blocking(move || registry.reload()).await;
                    reloaded_tx.send_modify(|n| *n += 1);
                }
                Ok(_) => {}
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    });
    reloaded
}

/// The applets from `config.toml`, the frontend store they write into,
/// and the child processes behind `/applet/`.
pub struct AppletRegistry {
    pub data_root: PathBuf,
    /// The CLI's `--binary-dir`, kept so a rebuild can re-resolve
    /// against a config whose own `binary_dir` may have changed.
    binary_dir_override: Option<PathBuf>,
    state: std::sync::RwLock<RegistryState>,
    /// Held for the whole of a reload. The writer that just saved the
    /// config and the watcher that noticed the save both call in; the
    /// second must wait and then find the file already current, not
    /// reconcile from the same baseline and kill what the first started.
    reload: Mutex<()>,
    supervisor: Supervisor,
    /// See [`ENV_APPLET_SECRET_FILE`]. One per registry, so every applet this
    /// process starts answers to the same one.
    secret: String,
    /// Told after every write this gateway forwards: see [`crate::watch::Nudge`].
    after_writes: std::sync::OnceLock<crate::watch::Nudge>,
}

fn mint_secret() -> String {
    // Two v4 UUIDs, the same 244 bits the API token is made of.
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

struct RegistryState {
    /// The applet list as of the last start — what a config reload
    /// diffs against to decide what has to restart.
    entries: Vec<AppletEntry>,
    /// The directory the last start resolved commands against. Kept
    /// alongside `entries` because it is half of what an entry means:
    /// the same `command = "datalib-applet slack"` is a different
    /// program under a different `binary_dir`, so a change here
    /// invalidates every entry at once.
    binary_dir: Option<PathBuf>,
    store: crate::frontend::FrontendStore,
    /// applet id → why its write failed, for the ones that did.
    errors: BTreeMap<String, String>,
    /// Size and mtime of `config.toml` as of the last rebuild. `None`
    /// when the file was absent, which is itself worth remembering:
    /// creating it has to count as a change.
    config_stamp: Option<(u64, std::time::SystemTime)>,
    /// Shape of the frontend tree as of the last scan. Separate from
    /// the config stamp because the two trigger different work: a
    /// config change re-runs every applet, while a file appearing in
    /// the store only needs a rescan. Conflating them would make a
    /// `PUT /api/lib` delete and rewrite every applet namespace.
    store_stamp: crate::frontend::StoreStamp,
}

/// What the config file looks like right now, for change detection.
/// Size *and* mtime, because a same-size same-second rewrite is
/// plausible for a small hand-edited file.
fn config_stamp_of(data_root: &Path) -> Option<(u64, std::time::SystemTime)> {
    let path = datalib_config::root_config_path(data_root);
    let md = std::fs::metadata(path).ok()?;
    Some((md.len(), md.modified().ok()?))
}

impl AppletRegistry {
    pub fn build(
        entries: Vec<AppletEntry>,
        data_root: PathBuf,
        binary_dir: Option<PathBuf>,
        read_only: ReadOnly,
    ) -> Self {
        Self::new(
            entries,
            data_root,
            binary_dir.clone(),
            binary_dir,
            START_TIMEOUT,
            read_only,
        )
    }

    fn new(
        entries: Vec<AppletEntry>,
        data_root: PathBuf,
        binary_dir_override: Option<PathBuf>,
        binary_dir: Option<PathBuf>,
        start_timeout: Duration,
        read_only: ReadOnly,
    ) -> Self {
        let mut supervisor = Supervisor::bounded(start_timeout);
        supervisor.read_only = read_only;
        let secret = mint_secret();
        // Without the file each applet refuses to start, which is what a
        // person sees; this says why.
        if let Err(e) = datalib_env::secret_file::write(&secret_file(&data_root), &secret) {
            tracing::error!("could not write the applets' secret: {e}");
        }
        // Nothing is running yet, so every entry starts and every
        // applet namespace is rebuilt.
        let errors = reconcile(
            &supervisor,
            &[],
            &entries,
            &data_root,
            binary_dir.as_deref(),
        );
        let store = crate::frontend::FrontendStore::scan(&data_root);
        let config_stamp = config_stamp_of(&data_root);
        let store_stamp = crate::frontend::StoreStamp::of(&data_root);
        Self {
            data_root,
            binary_dir_override,
            reload: Mutex::new(()),
            state: std::sync::RwLock::new(RegistryState {
                store_stamp,
                entries,
                binary_dir,
                store,
                errors,
                config_stamp,
            }),
            supervisor,
            secret,
            after_writes: std::sync::OnceLock::new(),
        }
    }

    /// Nudge the watch after every write forwarded from now on.
    pub fn nudge_after_writes(&self, nudge: crate::watch::Nudge) {
        let _ = self.after_writes.set(nudge);
    }

    pub fn from_data_root(
        data_root: &Path,
        binary_dir: Option<PathBuf>,
        read_only: ReadOnly,
    ) -> Self {
        // The *resolved* dir is what the start uses, the same one a
        // later reload will resolve. Handing `build` the bare override
        // instead would make boot resolve commands one way and the
        // first config edit resolve them another.
        Self::from_data_root_bounded(data_root, binary_dir, START_TIMEOUT, read_only)
    }

    /// [`from_data_root`](Self::from_data_root) with the start bound named.
    /// A test that drives an applet which never prints its port should pass
    /// a short one: the production bound is 20s, and waiting it out proves
    /// nothing the short one does not.
    pub fn from_data_root_bounded(
        data_root: &Path,
        binary_dir: Option<PathBuf>,
        start_timeout: Duration,
        read_only: ReadOnly,
    ) -> Self {
        let (entries, resolved) = load_entries(data_root, binary_dir.clone());
        Self::new(
            entries,
            data_root.to_path_buf(),
            binary_dir,
            resolved,
            start_timeout,
            read_only,
        )
    }

    /// Reconcile the running applets with `config.toml` as it is now.
    /// The two config writers call this before they answer, and
    /// [`watch_config`] calls it when the watcher reports a hand edit; a
    /// request never does. Cheap when the file has not moved (one
    /// `stat` and a store rescan), blocking when it has, since a rebuild
    /// execs one child per applet.
    pub fn reload(&self) {
        let _one_at_a_time = self.reload.lock().unwrap_or_else(|e| e.into_inner());
        let current = config_stamp_of(&self.data_root);
        let (prev_entries, prev_binary_dir) = {
            let Ok(state) = self.state.read() else { return };
            if state.config_stamp == current {
                // The config is unchanged, but the store may not be —
                // a `PUT /api/lib`, or a file dropped in by hand.
                drop(state);
                self.rescan_if_store_changed();
                return;
            }
            (state.entries.clone(), state.binary_dir.clone())
        };
        let (entries, binary_dir) = load_entries(&self.data_root, self.binary_dir_override.clone());

        // A different `binary_dir` can resolve every command to a
        // different program, so no entry survives that change however
        // unchanged its own text is. Passing an empty `prev` is how
        // that is said: nothing matches, everything restarts.
        let prev: &[AppletEntry] = if binary_dir == prev_binary_dir {
            &prev_entries
        } else {
            &[]
        };
        let errors = reconcile(
            &self.supervisor,
            prev,
            &entries,
            &self.data_root,
            binary_dir.as_deref(),
        );
        let store = crate::frontend::FrontendStore::scan(&self.data_root);

        let store_stamp = crate::frontend::StoreStamp::of(&self.data_root);
        if let Ok(mut state) = self.state.write() {
            state.entries = entries;
            state.binary_dir = binary_dir;
            state.store = store;
            state.errors = errors;
            state.config_stamp = current;
            state.store_stamp = store_stamp;
        }
    }

    pub fn rescan_if_store_changed(&self) {
        let current = crate::frontend::StoreStamp::of(&self.data_root);
        {
            let Ok(state) = self.state.read() else { return };
            if state.store_stamp == current {
                return;
            }
        }
        let store = crate::frontend::FrontendStore::scan(&self.data_root);
        if let Ok(mut state) = self.state.write() {
            state.store = store;
            state.store_stamp = current;
        }
    }

    pub fn frontend_view(&self) -> FrontendView {
        let Ok(state) = self.state.read() else {
            return FrontendView::default();
        };
        FrontendView {
            namespaces: state.store.view().clone(),
            applet_errors: state.errors.clone(),
        }
    }

    pub fn read_component(&self, hash: &str) -> Option<Vec<u8>> {
        self.state.read().ok()?.store.read_component(hash)
    }

    fn configured_ids(&self) -> Vec<String> {
        self.state
            .read()
            .map(|s| s.entries.iter().map(|e| e.id.clone()).collect())
            .unwrap_or_default()
    }

    fn entry(&self, id: &str) -> Option<AppletEntry> {
        self.state
            .read()
            .ok()?
            .entries
            .iter()
            .find(|e| e.id == id)
            .cloned()
    }

    /// Proxy one request to an applet, starting it if it is not already
    /// running.
    pub fn proxy(
        &self,
        id: &str,
        method: &str,
        path_and_query: &str,
        content_type: Option<&str>,
        body: &[u8],
        hangup: &Hangup,
    ) -> Result<ProxyResponse, ProxyError> {
        // Configured but not running is a different failure from not
        // configured at all, and the message says which.
        let socket = match self.supervisor.socket(id) {
            Some(s) => s,
            None if self.entry(id).is_some() => {
                let why = self
                    .state
                    .read()
                    .ok()
                    .and_then(|s| s.errors.get(id).cloned())
                    .unwrap_or_else(|| "it is not running".to_string());
                return Err(ProxyError::Failed(format!("applet {id:?}: {why}")));
            }
            // Not in the list. That has two very different causes, and
            // they must not produce the same message: the applet really
            // isn't configured, or the config could not be read at all
            // — which yields an empty list and so reports every applet
            // as missing. Saying "no applet \"unified_grid_and_search_index\"" when the
            // truth is "your config.toml has a syntax error" sends
            // people looking in exactly the wrong place.
            None => {
                return Err(ProxyError::Failed(
                    match config_load_error(&self.data_root, id) {
                        Some(why) => format!(
                            "applet {id:?} is unavailable because {} could not be loaded: {why}",
                            datalib_config::root_config_path(&self.data_root).display()
                        ),
                        None => {
                            return Err(ProxyError::NoSuchApplet {
                                id: id.to_string(),
                                configured: self.configured_ids(),
                            })
                        }
                    },
                ))
            }
        };
        // A write the browser gave up on still lands whole: cut off
        // halfway, it could leave a store's uncommitted rows behind.
        let answer = forward_within(
            &socket,
            method,
            path_and_query,
            content_type,
            body,
            Some(&self.secret),
            APPLET_READ_TIMEOUT,
            (!is_write(method)).then_some(hangup),
        );
        if let Ok(r) = &answer {
            self.supervisor.note_sql_work(id, r.sql_work.as_deref());
        }
        if answer.is_ok() && is_write(method) {
            if let Some(nudge) = self.after_writes.get() {
                nudge.an_applet_wrote();
            }
        }
        answer.map_err(|e| match e {
            ProxyError::TimedOut(why) => ProxyError::TimedOut(format!("applet {id:?} {why}")),
            other => other,
        })
    }
}

/// Whether a request can have changed what an applet holds.
fn is_write(method: &str) -> bool {
    !matches!(method, "GET" | "HEAD" | "OPTIONS")
}

/// The whole frontend, as one document.
#[derive(Debug, Default, Serialize)]
pub struct FrontendView {
    /// namespace → its components and any files it could not use.
    pub namespaces: BTreeMap<String, crate::frontend::NamespaceView>,
    /// Applets that failed to start. Their namespace is absent, since
    /// an applet writes it as it comes up; saying which one broke beats
    /// an empty gallery.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub applet_errors: BTreeMap<String, String>,
}

fn reconcile(
    supervisor: &Supervisor,
    prev: &[AppletEntry],
    next: &[AppletEntry],
    data_root: &Path,
    binary_dir: Option<&Path>,
) -> BTreeMap<String, String> {
    // `socket` is also the liveness check, and it reaps: an applet that
    // died since it was started reports gone here and gets started
    // again, rather than being kept with a socket nothing is listening
    // on. That also means a config edit retries an applet that failed
    // to start last time.
    let keep: BTreeSet<String> = next
        .iter()
        .filter(|e| prev.contains(e) && supervisor.socket(&e.id).is_some())
        .map(|e| e.id.clone())
        .collect();

    supervisor.stop_except(&keep);

    let to_start: Vec<&AppletEntry> = next.iter().filter(|e| !keep.contains(&e.id)).collect();

    let root = match frontend_root(data_root) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("applets: {e:#}");
            return to_start
                .iter()
                .map(|e2| (e2.id.clone(), format!("{e:#}")))
                .collect();
        }
    };
    prune_namespaces(&root, &keep);

    let mut errors = BTreeMap::new();
    std::thread::scope(|scope| {
        let handles: Vec<_> = to_start
            .iter()
            .map(|entry| {
                let dir = root.join(&entry.id);
                scope.spawn(move || {
                    (
                        entry.id.clone(),
                        supervisor.start(entry, data_root, binary_dir, &dir),
                    )
                })
            })
            .collect();
        for h in handles {
            if let Ok((id, Err(e))) = h.join() {
                tracing::warn!(applet = %id, "{e}");
                errors.insert(id, e);
            }
        }
    });
    errors
}

/// Why the applet a request asked for is not in the list, when the
/// config is the reason — `None` when the config is fine, or simply
/// isn't there yet, which is the normal state of a fresh root rather
/// than an error.
fn config_load_error(data_root: &Path, id: &str) -> Option<String> {
    let path = datalib_config::root_config_path(data_root);
    if !path.exists() {
        return None;
    }
    let (checked, _) = datalib_step_graph::config_check::load_graded(&path).ok()?;
    if let Some(d) = checked
        .diagnostics
        .iter()
        .find(|d| d.id() == Some(id) && d.severity.drops_the_entry())
    {
        return Some(d.describe());
    }
    checked.is_fatal().then(|| {
        checked
            .diagnostics
            .first()
            .map_or_else(String::new, |d| d.describe())
    })
}

fn load_entries(
    data_root: &Path,
    binary_dir: Option<PathBuf>,
) -> (Vec<AppletEntry>, Option<PathBuf>) {
    let cfg_path = datalib_config::root_config_path(data_root);
    match datalib_step_graph::config_check::load_graded(&cfg_path) {
        Ok((checked, _)) => {
            // Resolve `binary_dir` exactly the way the DAG runner does,
            // so `command = "datalib-applet slack"` finds the same binary
            // whether a step or an applet names it.
            let dir =
                datalib_config::resolve_binary_dir(&checked.cfg, binary_dir.as_deref(), data_root);
            // `checked.cfg.applets` is already only the entries that
            // loaded: a bad entry costs its own applet and no other.
            for d in checked.diagnostics.iter().filter(|d| {
                d.entry.as_ref().map(|e| e.kind) == Some(datalib_config::EntryKind::Applet)
                    || d.severity == datalib_config::Severity::Fatal
            }) {
                tracing::warn!("applets: {}", d.describe());
            }
            (checked.cfg.applets, dir)
        }
        // No config yet is the normal state of a fresh data root; it is
        // not an error and must not stop the server. A file we cannot
        // even read is a different thing entirely.
        Err(e) => {
            if cfg_path.exists() {
                tracing::warn!("applets: config could not be read, none will start: {e:#}");
            }
            (Vec::new(), binary_dir)
        }
    }
}

// Supervision

struct Running {
    socket: PathBuf,
    /// Holds the socket's directory, which goes when this does.
    _socket_dir: tempfile::TempDir,
    child: Child,
    _watch: Option<datalib_step_sandbox::Watch>,
}

/// What an applet's stdout said about its start.
enum Ready {
    Listening,
    /// It printed [`APPLET_READY_LINE`] and [`READ_ONLY_WORD`].
    ListeningReadOnly,
    /// It printed [`RETIRED_PORT_LINE`]: it was written for a gateway that
    /// proxied to a TCP port.
    OnATcpPort,
}

/// The applet servers, all of them, started at boot and kept running.
pub struct Supervisor {
    running: Mutex<BTreeMap<String, Running>>,
    /// [`START_TIMEOUT`], except where a caller narrowed it.
    start_timeout: Duration,
    /// Whether each applet is started read-only and must say it answers
    /// only reads ([`READ_ONLY_WORD`]).
    read_only: ReadOnly,
    memory: crate::applet_memory::AppletMemory,
    /// What each applet's statements did, by applet and name, summed from
    /// the [`datalib_sql_work::SQL_WORK_HEADER`] of every answer since the
    /// server started.
    sql_work: Mutex<BTreeMap<String, datalib_sql_work::ByTag>>,
}

impl Default for Supervisor {
    fn default() -> Self {
        Self::bounded(START_TIMEOUT)
    }
}

impl Supervisor {
    fn bounded(start_timeout: Duration) -> Self {
        Self {
            running: Mutex::new(BTreeMap::new()),
            start_timeout,
            read_only: ReadOnly::Off,
            memory: Default::default(),
            sql_work: Mutex::new(BTreeMap::new()),
        }
    }

    fn note_sql_work(&self, id: &str, header: Option<&str>) {
        let Some(worked) = header.and_then(|h| serde_json::from_str(h).ok()) else {
            return;
        };
        let mut all = self.sql_work.lock().unwrap_or_else(|e| e.into_inner());
        datalib_sql_work::merge_into(all.entry(id.to_string()).or_default(), &worked);
    }

    fn start(
        &self,
        entry: &AppletEntry,
        data_root: &Path,
        binary_dir: Option<&Path>,
        frontend_dir: &Path,
    ) -> Result<PathBuf, String> {
        let socket_dir = tempfile::Builder::new()
            .prefix("datalib-")
            .tempdir_in(socket_parent())
            .map_err(|e| format!("applet {:?}: make its socket's directory: {e}", entry.id))?;
        let (mut cmd, hold) = base_command(entry, data_root, binary_dir, socket_dir.path())
            .map_err(|e| format!("applet {:?}: {e:#}", entry.id))?;
        let socket = socket_dir.path().join("s");
        if self.read_only.is_on() {
            cmd.arg(format!("--{}", datalib_env::APPLET_READ_ONLY_FLAG));
        }
        cmd.arg("--socket")
            .arg(&socket)
            .arg("--frontend-dir")
            .arg(frontend_dir);
        // In the environment, as the runner hands a step its params:
        // they can hold tokens, and argv is readable by every user.
        match entry
            .params_json()
            .map_err(|e| format!("applet {:?}: params: {e:#}", entry.id))?
        {
            Some(params) => {
                let json = serde_json::to_string(&params)
                    .map_err(|e| format!("applet {:?}: params → JSON: {e}", entry.id))?;
                cmd.env(datalib_step_protocol::env::DATALIB_DAG_PARAMS, json);
            }
            None => {
                cmd.env_remove(datalib_step_protocol::env::DATALIB_DAG_PARAMS);
            }
        }
        // stdin is not an input channel — nothing is ever written to it. It is
        // a liveness pipe: whatever ends us, including a SIGKILL that runs no
        // code at all, the kernel closes the write end and the applet's read
        // end goes to EOF. That is the one signal that survives SIGKILL, which
        // is why the shutdown handler in `main` is not enough by itself.
        //
        // The env var is how the applet knows this stdin means that; see
        // `datalib_parent_watch`.
        cmd.stdin(Stdio::piped());
        cmd.env(datalib_parent_watch::ENV_VAR, "0");
        // stdout is the readiness channel; stderr is the log, captured
        // so a server that dies on startup can say why. Without the
        // latter the only symptom is a readiness failure, which names
        // the applet and nothing about the cause.
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("applet {:?}: spawn {:?}: {e}", entry.id, entry.command))?;
        let watch = watch_sandbox(hold, &entry.id);

        // Drain stderr on a detached thread that both forwards each
        // line and keeps the tail in a shared buffer.
        let tail = Arc::new(Mutex::new(Vec::<String>::new()));
        let (stderr_eof_tx, stderr_eof) = std::sync::mpsc::channel::<()>();
        if let Some(stderr) = child.stderr.take() {
            let tail = tail.clone();
            let id = entry.id.clone();
            std::thread::spawn(move || {
                let reader = std::io::BufReader::new(stderr);
                for line in reader.lines().map_while(Result::ok) {
                    relay_applet_line(&id, &line);
                    if let Ok(mut t) = tail.lock() {
                        t.push(line);
                        // Bounded: this lives as long as the applet.
                        if t.len() > 40 {
                            t.drain(..20);
                        }
                    }
                }
                let _ = stderr_eof_tx.send(());
            });
        }

        // Read stdout on its own detached thread, for the same reason,
        // and forward the first `DATALIB_APPLET_READY` line here. The
        // thread keeps draining afterwards: a chatty applet that filled
        // the pipe would otherwise block on its own logging forever.
        let (ready_tx, ready) = std::sync::mpsc::channel::<Option<Ready>>();
        if let Some(stdout) = child.stdout.take() {
            let id = entry.id.clone();
            std::thread::spawn(move || {
                let reader = std::io::BufReader::new(stdout);
                let mut announced = false;
                for line in reader.lines().map_while(Result::ok) {
                    let said = line.trim();
                    let ready = if announced {
                        None
                    } else if said == APPLET_READY_LINE {
                        Some(Ready::Listening)
                    } else if said
                        .strip_prefix(APPLET_READY_LINE)
                        .and_then(|rest| rest.strip_prefix(' '))
                        == Some(READ_ONLY_WORD)
                    {
                        Some(Ready::ListeningReadOnly)
                    } else if said.starts_with(RETIRED_PORT_LINE) {
                        Some(Ready::OnATcpPort)
                    } else {
                        None
                    };
                    match ready {
                        Some(ready) => {
                            announced = true;
                            let _ = ready_tx.send(Some(ready));
                        }
                        // Anything else on stdout is just output. An
                        // applet is not required to keep it clean.
                        None => relay_applet_line(&id, &line),
                    }
                }
                if !announced {
                    let _ = ready_tx.send(None);
                }
            });
        }

        let read_only = self.read_only.is_on();
        match ready.recv_timeout(self.start_timeout) {
            Ok(Some(Ready::Listening)) if !read_only => {}
            Ok(Some(Ready::ListeningReadOnly)) if read_only => {}
            // `None` is EOF with no ready line printed — the applet
            // exited, or closed stdout, before it was ready. Either
            // way it is not something this gateway can proxy to.
            // `Err` is the timeout, or the reader thread going away.
            outcome => {
                // Kill *and reap*: `std::process::Child` has no reaping
                // Drop, so a bare `kill` leaves a zombie for the
                // gateway's lifetime.
                let _ = child.kill();
                let _ = child.wait();
                // An applet that closed stdout has usually just died,
                // and its last words — the reason — may still be in the
                // stderr pipe. Wait for that reader to finish so the
                // message is complete rather than whatever had arrived
                // by now. Bounded, because a surviving grandchild can
                // hold the pipe open; skipped entirely on the timeout
                // path, where the child is hung rather than dying and
                // there is nothing more to come.
                if matches!(
                    outcome,
                    Ok(None) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
                ) {
                    let _ = stderr_eof.recv_timeout(Duration::from_secs(2));
                }
                let collected = tail.lock().map(|t| t.join("\n")).unwrap_or_default();
                let detail = if collected.trim().is_empty() {
                    String::new()
                } else {
                    format!("; stderr: {}", tail_lines(&collected, 20))
                };
                let why = match outcome {
                    Ok(Some(Ready::Listening)) => format!(
                        "the library is served read-only, and the applet, started with \
                         `--{flag}`, printed `{APPLET_READY_LINE}` without `{READ_ONLY_WORD}`: \
                         it did not say it answers only reads (docs/dev/applets.md)",
                        flag = datalib_env::APPLET_READ_ONLY_FLAG
                    ),
                    Ok(Some(Ready::ListeningReadOnly)) => format!(
                        "it printed `{APPLET_READY_LINE} {READ_ONLY_WORD}`, but the library is \
                         not served read-only and it was not started with `--{}`",
                        datalib_env::APPLET_READ_ONLY_FLAG
                    ),
                    Ok(Some(Ready::OnATcpPort)) => format!(
                        "printed `{RETIRED_PORT_LINE}…`: it listens on a TCP port, and the \
                         gateway now reaches an applet only on the unix socket `--socket` \
                         names, once it prints `{APPLET_READY_LINE}` (docs/dev/applets.md)"
                    ),
                    Ok(None) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        format!("exited without printing {APPLET_READY_LINE}")
                    }
                    _ => format!(
                        "did not print {APPLET_READY_LINE} within {:?}",
                        self.start_timeout
                    ),
                };
                return Err(format!("applet {:?}: {why}{detail}", entry.id));
            }
        };

        self.memory.track(&entry.id, child.id());
        if let Ok(mut map) = self.running.lock() {
            map.insert(
                entry.id.clone(),
                Running {
                    socket: socket.clone(),
                    _socket_dir: socket_dir,
                    child,
                    _watch: watch,
                },
            );
        }
        Ok(socket)
    }

    fn socket(&self, id: &str) -> Option<PathBuf> {
        let mut map = self.running.lock().ok()?;
        let r = map.get_mut(id)?;
        // A child that exited leaves a socket nothing answers on; reap it
        // and report gone.
        match r.child.try_wait() {
            Ok(None) => Some(r.socket.clone()),
            _ => {
                if let Some(mut dead) = map.remove(id) {
                    let waited = dead.child.wait();
                    let status = waited
                        .as_ref()
                        .map_or_else(|e| format!("wait failed: {e}"), |s| s.to_string());
                    let peak_rss_bytes = self
                        .memory
                        .mark_ended(id, waited.ok())
                        .map(|r| r.peak_rss_bytes);
                    tracing::error!(
                        applet = %id,
                        pid = dead.child.id(),
                        %status,
                        peak_rss_bytes,
                        "the applet exited; it starts again when the config next changes"
                    );
                }
                None
            }
        }
    }

    /// Stop every applet whose id is not in `keep`, reaping as it
    /// goes.
    fn stop_except(&self, keep: &BTreeSet<String>) {
        let Ok(mut map) = self.running.lock() else {
            return;
        };
        let doomed: Vec<String> = map
            .keys()
            .filter(|id| !keep.contains(id.as_str()))
            .cloned()
            .collect();
        for id in doomed {
            if let Some(mut r) = map.remove(&id) {
                let _ = r.child.kill();
                // Reap: `kill` only signals, and an unwaited child stays
                // a zombie until its parent exits.
                let waited = r.child.wait().ok();
                let peak_rss_bytes = self
                    .memory
                    .mark_ended(&id, waited)
                    .map(|r| r.peak_rss_bytes);
                tracing::info!(applet = %id, peak_rss_bytes, "stopped the applet");
            }
        }
    }

    fn stop_all(&self) {
        self.stop_except(&BTreeSet::new());
    }
}

impl AppletRegistry {
    pub fn shutdown(&self) {
        self.supervisor.stop_all();
    }

    pub fn memory(&self) -> BTreeMap<String, crate::applet_memory::Reading> {
        self.supervisor.memory.readings()
    }

    /// What each applet's statements have done since the server started.
    pub fn sql_work(&self) -> BTreeMap<String, datalib_sql_work::ByTag> {
        self.supervisor
            .sql_work
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.stop_all();
    }
}

// `Drop` alone does not stop the applets in two cases, each with its
// own answer (#238):
//
// 1. a signal that ends the process without unwinding: the shutdown
//    handler in `main` stops them;
// 2. SIGKILL, which runs no code: each applet's stdin is a liveness
//    pipe the kernel closes (see the spawn above).

// The proxy

#[derive(Debug)]
pub struct ProxyResponse {
    pub status: u16,
    pub content_type: String,
    /// What the applet says it read to answer, in
    /// [`datalib_sql_work::ROWS_READ_HEADER`].
    pub rows_read: Option<u64>,
    /// What its statements did to answer, as JSON by name, in
    /// [`datalib_sql_work::SQL_WORK_HEADER`].
    pub sql_work: Option<String>,
    pub body: Vec<u8>,
}

/// Percent-encode a path the router has already decoded, so it can be
/// put back on a request line. Every byte outside RFC 3986's `pchar` set
/// (and `/`) is encoded, `%` included: the router decoded `%2F` and `%0D`
/// along with everything else, and a bare CR, LF or space here would let
/// a caller end the request line and write headers of their own.
pub fn encode_path(decoded: &str) -> String {
    let mut out = String::with_capacity(decoded.len());
    for b in decoded.bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b':'
                    | b'@'
                    | b'/'
            );
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Why a request did not reach the applet and back. A timeout is its own
/// kind because it is the gateway giving up on a live applet, not the
/// applet failing, and the caller answers it with 504 rather than 502.
/// An id the config lacks carries the ids it has, so the refusal can name
/// them; its message stays exactly `no applet "<id>"`, which the UI
/// matches to tell an absent applet from a broken one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyError {
    TimedOut(String),
    Failed(String),
    NoSuchApplet { id: String, configured: Vec<String> },
}

impl std::fmt::Display for ProxyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProxyError::TimedOut(msg) | ProxyError::Failed(msg) => f.write_str(msg),
            ProxyError::NoSuchApplet { id, .. } => write!(f, "no applet {id:?}"),
        }
    }
}

/// One forwarded read's connection to its applet, held so that the side
/// waiting on it can hang up once its own caller has gone. The applet
/// then sees the connection close and drops the work (a search the
/// person has typed past) instead of finishing what nobody will read.
#[derive(Clone, Default)]
pub struct Hangup(Arc<Mutex<Line>>);

#[derive(Default)]
struct Line {
    stream: Option<AppletStream>,
    hung_up: bool,
}

impl Hangup {
    pub fn hang_up(&self) {
        let mut line = self.0.lock().unwrap_or_else(|p| p.into_inner());
        line.hung_up = true;
        if let Some(stream) = line.stream.take() {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }

    /// Keeps `stream` to hang up on; false when the caller already has.
    fn hold(&self, stream: &AppletStream) -> std::io::Result<bool> {
        let mut line = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if line.hung_up {
            return Ok(false);
        }
        line.stream = Some(stream.try_clone()?);
        Ok(true)
    }
}

/// Hangs up when dropped: held by a request's handler, which is dropped
/// when its caller goes away before the answer.
pub struct HangUpOnDrop(pub Hangup);

impl Drop for HangUpOnDrop {
    fn drop(&mut self) {
        self.0.hang_up();
    }
}

/// How long the gateway waits for the applet's next bytes — including
/// the first, which is the whole search for an applet that builds its
/// answer before sending it.
const APPLET_READ_TIMEOUT: Duration = Duration::from_secs(30);

pub fn forward(
    socket: &Path,
    method: &str,
    path_and_query: &str,
    content_type: Option<&str>,
    body: &[u8],
    secret: Option<&str>,
) -> Result<ProxyResponse, ProxyError> {
    forward_within(
        socket,
        method,
        path_and_query,
        content_type,
        body,
        secret,
        APPLET_READ_TIMEOUT,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn forward_within(
    socket: &Path,
    method: &str,
    path_and_query: &str,
    content_type: Option<&str>,
    body: &[u8],
    secret: Option<&str>,
    read_timeout: Duration,
    hangup: Option<&Hangup>,
) -> Result<ProxyResponse, ProxyError> {
    let failed = ProxyError::Failed;
    // The caller encodes; this is the check that it did, because the
    // request below is written by hand.
    if path_and_query
        .bytes()
        .any(|b| matches!(b, b'\r' | b'\n' | b' '))
    {
        return Err(failed(format!(
            "refusing to forward a malformed target {path_and_query:?}"
        )));
    }
    let mut stream =
        connect(socket).map_err(|e| failed(format!("connect {}: {e}", socket.display())))?;
    stream
        .set_read_timeout(Some(read_timeout))
        .map_err(|e| failed(e.to_string()))?;
    if let Some(hangup) = hangup {
        if !hangup.hold(&stream).map_err(|e| failed(e.to_string()))? {
            return Err(failed("the caller hung up".to_string()));
        }
    }

    let mut req =
        format!("{method} {path_and_query} HTTP/1.1\r\nHost: applet\r\nConnection: close\r\n");
    if let Some(secret) = secret {
        req.push_str(&format!("{APPLET_SECRET_HEADER}: {secret}\r\n"));
    }
    if !body.is_empty() {
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
        // Carry the caller's own content type. Hardcoding JSON here
        // would mislabel every form, text, or binary POST — and the
        // route accepts any method, so those are in scope.
        req.push_str(&format!(
            "Content-Type: {}\r\n",
            content_type.unwrap_or("application/octet-stream")
        ));
    }
    req.push_str("\r\n");
    stream
        .write_all(req.as_bytes())
        .map_err(|e| failed(format!("write request: {e}")))?;
    if !body.is_empty() {
        stream
            .write_all(body)
            .map_err(|e| failed(format!("write body: {e}")))?;
    }
    stream.flush().map_err(|e| failed(e.to_string()))?;

    let mut raw = Vec::new();
    if let Err(e) = stream.read_to_end(&mut raw) {
        return Err(read_error(&e, raw.len(), read_timeout));
    }
    parse_response(&raw).map_err(failed)
}

/// The connection to an applet: a unix socket, or on Windows a loopback
/// TCP stream (see the header).
#[cfg(unix)]
type AppletStream = std::os::unix::net::UnixStream;
#[cfg(windows)]
type AppletStream = std::net::TcpStream;

#[cfg(unix)]
fn connect(socket: &Path) -> std::io::Result<AppletStream> {
    AppletStream::connect(socket)
}

/// The loopback address the applet wrote at `socket` (see the header).
#[cfg(windows)]
fn connect(socket: &Path) -> std::io::Result<AppletStream> {
    let addr: std::net::SocketAddr = std::fs::read_to_string(socket)?
        .trim()
        .parse()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    if !addr.ip().is_loopback() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{addr} is not a loopback address"),
        ));
    }
    AppletStream::connect(addr)
}

/// A read timeout reaches us as `WouldBlock` on Unix ("Resource
/// temporarily unavailable", os error 35 on macOS) and `TimedOut` on
/// Windows; neither spelling tells a person what happened.
fn read_error(e: &std::io::Error, got: usize, waited: Duration) -> ProxyError {
    use std::io::ErrorKind::{TimedOut, WouldBlock};
    if !matches!(e.kind(), WouldBlock | TimedOut) {
        return ProxyError::Failed(format!("read response: {e}"));
    }
    let secs = waited.as_secs_f64();
    ProxyError::TimedOut(if got == 0 {
        format!("did not answer within {secs}s")
    } else {
        format!("sent {got} bytes and then nothing for {secs}s")
    })
}

fn parse_response(raw: &[u8]) -> Result<ProxyResponse, String> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "applet response had no header terminator".to_string())?;
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let body = raw[split + 4..].to_vec();

    let mut lines = head.lines();
    let status_line = lines.next().unwrap_or_default();
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("applet response has no status: {status_line:?}"))?;
    let mut content_type = "application/octet-stream".to_string();
    let mut rows_read = None;
    let mut sql_work = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim();
            if k.eq_ignore_ascii_case("content-type") {
                content_type = v.trim().to_string();
            } else if k.eq_ignore_ascii_case(datalib_sql_work::ROWS_READ_HEADER) {
                rows_read = v.trim().parse().ok();
            } else if k.eq_ignore_ascii_case(datalib_sql_work::SQL_WORK_HEADER) {
                sql_work = Some(v.trim().to_string());
            }
        }
    }
    Ok(ProxyResponse {
        status,
        content_type,
        rows_read,
        sql_work,
        body,
    })
}

/// Logs one line an applet wrote as this server's line about it, the way
/// the runner relays a step's: a tracing-JSON line at its own level, with
/// the applet's target and fields beside it; anything else at `info`.
/// Log each thing the applet tried and its sandbox refused, as an error.
/// An applet has no step folder, so no problem row: the log is the record.
fn watch_sandbox(
    hold: datalib_step_sandbox::Hold,
    id: &str,
) -> Option<datalib_step_sandbox::Watch> {
    let applet = id.to_string();
    let watched = hold.watch(move |a| {
        tracing::error!(
            applet = %applet,
            pid = a.pid,
            program = %a.program,
            what = %a.what,
            "the sandbox refused {} (pid {}) {}: this applet may not reach the network",
            a.program,
            a.pid,
            a.what
        );
    });
    match watched {
        Ok(watch) => Some(watch),
        Err(e) => {
            tracing::error!(
                applet = %id,
                "cannot watch the applet's sandbox, so what it refuses goes unreported: {e}"
            );
            None
        }
    }
}

fn relay_applet_line(id: &str, line: &str) {
    use app_schema::runs::LogLevel;
    let Some(e) = datalib_step_protocol::parse_envelope(line) else {
        tracing::info!(applet = %id, "{line}");
        return;
    };
    let target = e.target.as_deref();
    let fields = e.fields.map(|f| serde_json::Value::Object(f).to_string());
    let fields = fields.as_deref();
    let msg = &e.msg;
    match e.level {
        LogLevel::Error => {
            tracing::error!(applet = %id, applet_target = target, applet_fields = fields, "{msg}")
        }
        LogLevel::Warn => {
            tracing::warn!(applet = %id, applet_target = target, applet_fields = fields, "{msg}")
        }
        LogLevel::Info => {
            tracing::info!(applet = %id, applet_target = target, applet_fields = fields, "{msg}")
        }
        LogLevel::Debug => {
            tracing::debug!(applet = %id, applet_target = target, applet_fields = fields, "{msg}")
        }
        LogLevel::Trace => {
            tracing::trace!(applet = %id, applet_target = target, applet_fields = fields, "{msg}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `split_command` wraps the same `shlex::split` the DAG runner
    /// uses for a step, so the two entry kinds cannot disagree about
    /// quoting. What is worth pinning here is the error framing: a
    /// broken `command` must name the applet, since that is the only
    /// way the user knows which config entry to fix.
    #[test]
    fn split_command_accepts_shell_quoting() {
        assert_eq!(
            split_command("a", r#"prog "two words" 'and more'"#).unwrap(),
            vec!["prog", "two words", "and more"]
        );
    }

    #[test]
    fn split_command_names_the_applet_when_it_fails() {
        let err = split_command("slack_work", r#"prog "unbalanced"#).unwrap_err();
        assert!(err.to_string().contains("slack_work"), "{err}");
        let err = split_command("slack_work", "   ").unwrap_err();
        assert!(err.to_string().contains("empty command"), "{err}");
    }

    /// The order is the contract: an applet must resolve a bare command
    /// the same way a step does, or the documented install location
    /// only works for half the config file.
    #[test]
    fn child_path_prepends_binary_dir_then_the_library_bin_dir() {
        let bin = PathBuf::from("/opt/datalib/bin");
        let user = PathBuf::from("/lib/system/bin");
        let joined = child_path(Some(&bin), Some(user.clone()))
            .unwrap()
            .expect("some path");
        let parts: Vec<PathBuf> = std::env::split_paths(&joined).collect();
        assert_eq!(parts[0], bin);
        assert_eq!(parts[1], user);
        // …and the inherited PATH still follows, so packaged binaries
        // stay reachable.
        assert!(parts.len() > 2, "inherited PATH was dropped: {parts:?}");
    }

    #[test]
    fn child_path_does_not_repeat_a_dir() {
        let dir = PathBuf::from("/lib/system/bin");
        let joined = child_path(Some(&dir), Some(dir.clone()))
            .unwrap()
            .expect("some path");
        let parts: Vec<PathBuf> = std::env::split_paths(&joined).collect();
        assert_eq!(parts.iter().filter(|p| **p == dir).count(), 1, "{parts:?}");
    }

    /// With no config `binary_dir`, the library's `system/bin` still
    /// comes first.
    #[test]
    fn child_path_works_without_a_binary_dir() {
        let user = PathBuf::from("/lib/system/bin");
        let joined = child_path(None, Some(user.clone()))
            .unwrap()
            .expect("some path");
        let parts: Vec<PathBuf> = std::env::split_paths(&joined).collect();
        assert_eq!(parts[0], user);
    }

    /// A decoded path goes back on the wire encoded: a space, a CR/LF pair
    /// and a literal `%` must not reach the request line as themselves.
    #[test]
    fn encode_path_makes_a_decoded_path_safe_for_a_request_line() {
        assert_eq!(encode_path("/chat/u/a b.md"), "/chat/u/a%20b.md");
        assert_eq!(encode_path("/x\r\nEvil: 1"), "/x%0D%0AEvil:%201");
        assert_eq!(encode_path("/100%"), "/100%25");
        assert_eq!(encode_path("/search"), "/search");
        assert_eq!(encode_path("/é"), "/%C3%A9");
    }

    /// A read whose caller gave up closes its connection to the applet
    /// at once, so the applet stops working on it; the gateway's own
    /// read timeout would hold it open for 30 s, through the whole search.
    #[test]
    fn hanging_up_closes_the_connection_to_the_applet() {
        let (_dir, socket, listener) = listening();
        let (asked_tx, asked) = std::sync::mpsc::channel();
        let (closed_tx, closed) = std::sync::mpsc::channel();
        let applet = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf);
            asked_tx.send(()).unwrap();
            while matches!(sock.read(&mut buf), Ok(n) if n > 0) {}
            closed_tx.send(()).unwrap();
        });
        let hangup = Hangup::default();
        let gateway = {
            let hangup = hangup.clone();
            let socket = socket.clone();
            std::thread::spawn(move || {
                forward_within(
                    &socket,
                    "GET",
                    "/search",
                    None,
                    b"",
                    None,
                    APPLET_READ_TIMEOUT,
                    Some(&hangup),
                )
            })
        };
        asked
            .recv_timeout(Duration::from_secs(10))
            .expect("the request never reached the applet");

        drop(HangUpOnDrop(hangup.clone()));
        closed
            .recv_timeout(Duration::from_secs(10))
            .expect("the applet's connection stayed open after the hang-up");
        assert!(gateway.join().unwrap().is_err());
        applet.join().unwrap();

        let (_idle_dir, idle, _idle) = listening();
        let err = forward_within(
            &idle,
            "GET",
            "/search",
            None,
            b"",
            None,
            APPLET_READ_TIMEOUT,
            Some(&hangup),
        )
        .expect_err("a caller that hung up first is not forwarded");
        assert_eq!(err, ProxyError::Failed("the caller hung up".into()));
    }

    #[test]
    fn forward_refuses_an_unencoded_target() {
        let err = match forward(
            Path::new("/nowhere"),
            "GET",
            "/x\r\nEvil: 1",
            None,
            b"",
            None,
        ) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("a target with CR/LF in it was forwarded"),
        };
        assert!(err.contains("malformed"), "{err}");
    }

    /// A unix socket listening in a directory of its own, which the
    /// caller keeps for as long as it needs the socket.
    fn listening() -> (tempfile::TempDir, PathBuf, std::os::unix::net::UnixListener) {
        let dir = tempfile::Builder::new()
            .prefix("datalib-")
            .tempdir_in(socket_parent())
            .unwrap();
        let socket = dir.path().join("s");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        (dir, socket, listener)
    }

    /// An applet that accepts and then says nothing. The request is read
    /// before anything is written, so the gateway's write never fails.
    fn silent_applet(
        prefix: &'static [u8],
    ) -> (tempfile::TempDir, PathBuf, std::thread::JoinHandle<()>) {
        let (dir, socket, listener) = listening();
        let handle = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf);
            sock.write_all(prefix).unwrap();
            // Hold the socket open until the gateway hangs up.
            let _ = sock.read(&mut buf);
        });
        (dir, socket, handle)
    }

    /// The error that reached the grid as "read response: Resource
    /// temporarily unavailable (os error 35)" — the gateway's own read
    /// timeout, which must say so and be told apart from a failure.
    #[test]
    fn a_silent_applet_is_a_timeout_that_says_how_long() {
        let (_dir, socket, applet) = silent_applet(b"");
        let err = forward_within(
            &socket,
            "GET",
            "/search",
            None,
            b"",
            None,
            Duration::from_millis(200),
            None,
        )
        .expect_err("nothing was sent");
        assert_eq!(
            err,
            ProxyError::TimedOut("did not answer within 0.2s".into())
        );
        applet.join().unwrap();
    }

    #[test]
    fn an_applet_that_stalls_mid_answer_says_how_far_it_got() {
        let (_dir, socket, applet) = silent_applet(b"HTTP/1.1 200 OK\r\n");
        let err = forward_within(
            &socket,
            "GET",
            "/search",
            None,
            b"",
            None,
            Duration::from_millis(200),
            None,
        )
        .expect_err("the answer never finished");
        assert_eq!(
            err,
            ProxyError::TimedOut("sent 17 bytes and then nothing for 0.2s".into())
        );
        applet.join().unwrap();
    }

    #[test]
    fn parses_a_minimal_response() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"ok\":true}";
        let r = parse_response(raw).unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.content_type, "application/json");
        assert_eq!(r.body, b"{\"ok\":true}");
    }

    #[test]
    fn reports_a_missing_header_terminator() {
        assert!(parse_response(b"HTTP/1.1 200 OK").is_err());
    }

    /// A running applet's memory is read from its whole process tree:
    /// the shell here holds a megabyte or two, the `dd` below it a 64 MiB
    /// buffer. Stopping the applet drops its reading.
    #[cfg(unix)]
    #[test]
    fn a_running_applets_memory_counts_what_it_spawned() {
        const BUFFER: u64 = 64 * 1024 * 1024;
        let root = tempfile::tempdir().unwrap();
        let holder_pid = root.path().join("holder.pid");
        // dd rewrites its buffer for as long as it runs, so the pages stay
        // active: an idle buffer is compressed or swapped out of RSS once
        // the machine is under memory pressure, which a full test run is.
        // The test kills it; the watchdog bounds it if the test cannot.
        let script = format!(
            "dd if=/dev/zero of=/dev/null bs=67108864 count=1000000 2>/dev/null & d=$!; \
             (sleep 60; kill $d) >/dev/null 2>&1 & \
             echo $d > '{}'; echo {APPLET_READY_LINE}; wait $d",
            holder_pid.display(),
        );
        let entry = AppletEntry {
            id: "mem".into(),
            group: None,
            command: format!("/bin/sh -c {}", shlex::try_quote(&script).unwrap()),
            params: None,
            env: BTreeMap::new(),
            network: datalib_config::Network::None,
        };
        // A stopped applet's children are not in a group the gateway
        // signals, so the test ends the holder itself, on every path out.
        struct KillHolder(PathBuf);
        impl Drop for KillHolder {
            fn drop(&mut self) {
                if let Some(pid) = std::fs::read_to_string(&self.0)
                    .ok()
                    .and_then(|p| p.trim().parse().ok())
                {
                    // The dd this test started.
                    if let Some(pid) = rustix::process::Pid::from_raw(pid) {
                        let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
                    }
                }
            }
        }
        let _holder = KillHolder(holder_pid);
        let supervisor = Supervisor::default();
        supervisor
            .start(&entry, root.path(), None, root.path())
            .expect("the applet said it was ready");

        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let rss = || supervisor.memory.readings().get("mem").map(|r| r.rss_bytes);
        while rss().unwrap_or(0) < BUFFER {
            assert!(
                std::time::Instant::now() < deadline,
                "no reading counted the applet's child: {:?}",
                supervisor.memory.readings()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        supervisor.stop_all();

        assert_eq!(rss(), None, "a stopped applet keeps no reading");
    }

    fn shell_applet(id: &str, script: &str) -> AppletEntry {
        AppletEntry {
            id: id.into(),
            group: None,
            command: format!("/bin/sh -c {}", shlex::try_quote(script).unwrap()),
            params: None,
            env: BTreeMap::new(),
            network: datalib_config::Network::None,
        }
    }

    /// A read-only gateway starts each applet with `--read-only`, and keeps
    /// only one that answers `read_only`; a gateway that is not read-only
    /// refuses an applet that says it is, rather than proxy to one that
    /// refuses writes.
    #[cfg(unix)]
    #[test]
    fn a_read_only_gateway_starts_only_an_applet_that_says_read_only() {
        let root = tempfile::tempdir().unwrap();
        let says_when_asked = shell_applet(
            "asked",
            // `sh -c` puts the first argument after the script in `$0`.
            &format!(
                "case \" $0 $* \" in *' --{} '*) echo '{APPLET_READY_LINE} {READ_ONLY_WORD}';; \
                 *) echo {APPLET_READY_LINE};; esac; sleep 30",
                datalib_env::APPLET_READ_ONLY_FLAG
            ),
        );
        let never_says = shell_applet("plain", &format!("echo {APPLET_READY_LINE}; sleep 30"));
        let always_says = shell_applet(
            "always",
            &format!("echo '{APPLET_READY_LINE} {READ_ONLY_WORD}'; sleep 30"),
        );
        let start = |read_only: ReadOnly, entry: &AppletEntry| {
            let mut supervisor = Supervisor::bounded(Duration::from_secs(20));
            supervisor.read_only = read_only;
            let started = supervisor.start(entry, root.path(), None, root.path());
            supervisor.stop_all();
            started
        };

        start(ReadOnly::On, &says_when_asked).expect("it was asked, and said read_only");
        start(ReadOnly::Off, &says_when_asked).expect("it was not asked, and did not say it");
        let refused = start(ReadOnly::On, &never_says).expect_err("it never says read_only");
        assert!(
            refused.contains("did not say it answers only reads"),
            "{refused}"
        );
        let refused = start(ReadOnly::Off, &always_says).expect_err("read_only, unasked");
        assert!(refused.contains("not served read-only"), "{refused}");
    }

    /// An applet written for the gateway that proxied to a TCP port is
    /// refused as soon as it prints its port, saying what changed, rather
    /// than after the whole wait.
    #[cfg(unix)]
    #[test]
    fn an_applet_that_prints_a_port_is_refused_at_once_saying_why() {
        let root = tempfile::tempdir().unwrap();
        let entry = AppletEntry {
            id: "old".into(),
            group: None,
            command: "/bin/sh -c 'echo DATALIB_APPLET_PORT=4321; sleep 30'".into(),
            params: None,
            env: BTreeMap::new(),
            network: datalib_config::Network::None,
        };
        let supervisor = Supervisor::bounded(Duration::from_secs(20));
        let started = std::time::Instant::now();
        let err = supervisor
            .start(&entry, root.path(), None, root.path())
            .expect_err("a port is not a socket");
        assert!(started.elapsed() < Duration::from_secs(10), "{err}");
        assert!(err.contains("--socket"), "{err}");
    }

    /// Left on, macOS's cache of freed large blocks kept a search applet
    /// at twice what it had in use. An entry's own `env` still wins.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_applet_starts_with_the_large_allocation_cache_off() {
        let root = tempfile::tempdir().unwrap();
        let set_to = |env: BTreeMap<String, String>| {
            let entry = AppletEntry {
                id: "p".into(),
                group: None,
                command: "/bin/sh".into(),
                params: None,
                env,
                network: datalib_config::Network::Any,
            };
            let (cmd, _hold) = base_command(&entry, root.path(), None, root.path()).unwrap();
            cmd.get_envs()
                .find(|(k, _)| *k == datalib_env::MALLOC_LARGE_CACHE)
                .and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        };
        assert_eq!(set_to(BTreeMap::new()).as_deref(), Some("0"));
        let on = [(datalib_env::MALLOC_LARGE_CACHE.to_string(), "1".to_string())];
        assert_eq!(set_to(on.into()).as_deref(), Some("1"));
    }

    /// An applet's `params` reach it as JSON in `DATALIB_DAG_PARAMS`, as
    /// a step's do, and nothing names them on its command line.
    #[cfg(unix)]
    #[test]
    fn an_applets_params_arrive_in_the_environment() {
        let root = tempfile::tempdir().unwrap();
        let seen = root.path().join("seen.txt");
        let script = format!(
            "printf '%s|%s' \"$*\" \"${{DATALIB_DAG_PARAMS-unset}}\" > '{}'; \
             echo {APPLET_READY_LINE}; sleep 30",
            seen.display(),
        );
        let entry = AppletEntry {
            id: "p".into(),
            group: None,
            command: format!("/bin/sh -c {} sh", shlex::try_quote(&script).unwrap()),
            params: Some(
                serde_json::from_value(serde_json::json!({"workspace": "enterprise"})).unwrap(),
            ),
            env: BTreeMap::new(),
            network: datalib_config::Network::None,
        };
        let supervisor = Supervisor::default();
        let socket = supervisor
            .start(&entry, root.path(), None, root.path())
            .expect("the applet said it was ready");
        supervisor.stop_all();
        assert!(
            !socket.parent().unwrap().exists(),
            "a stopped applet's socket directory is removed"
        );
        let seen = std::fs::read_to_string(&seen).unwrap();
        let (args, params) = seen.split_once('|').unwrap();
        assert!(!args.contains("enterprise"), "params on argv: {args}");
        assert!(!args.contains("--params-file"), "{args}");
        assert!(
            args.contains(&format!("--socket {}", socket.display())),
            "{args}"
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(params).unwrap(),
            serde_json::json!({"workspace": "enterprise"})
        );
    }
}
