//! axum router for the Datalib HTTP API.
//!
//! It serves the app, the config, the syncs and the stores' histories,
//! and passes everything about the data itself on to the applets.
//!
//! `config.toml` is the only config this side reads, in the shape the
//! loader in `datalib_config` accepts today; a root written in an
//! earlier shape is rewritten out of band by `datalib-migrate-config`.

use crate::starter::STARTER_CONFIG;
use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{header, Response, StatusCode},
    response::sse::{Event, KeepAlive, Sse},
    response::Json,
    routing::{any, get, post},
    Router,
};
use datalib_core::repo::DynAppRepo;
use datalib_supervisor_store::store::RequestRow;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

pub mod allowed_hosts;
pub mod applet_memory;
pub mod applets;
pub mod auth;
pub mod binaries;
pub mod boot;
pub mod config_upgrade;
pub mod connect;
mod data;
pub mod disk_free;
mod edited_files;
mod embed;
pub mod frontend;
pub mod history;
pub mod library_bin;
pub mod library_id;
pub mod lock;
pub mod logging;
pub mod loop_guard;
pub mod manage;
pub mod map_tiles;
pub mod oauth_client;
pub mod packages;
mod params_check;
pub mod plugins;
pub mod probe;
pub mod prometheus;
pub mod read_only;
pub mod remote_media;
pub mod request_log;
pub mod request_progress;
pub mod runs_view;
pub mod starter;
pub mod step_program;
pub mod supervisor;
pub mod ui_events;
mod ui_mirror;
pub mod ui_state;
pub mod usage;
pub mod watch;

pub use allowed_hosts::AllowedHosts;
pub use auth::ApiToken;
pub use boot::build_state;
pub use embed::FrameAncestors;
pub use read_only::ReadOnly;

#[derive(Clone)]
pub struct AppState {
    /// Data root on disk, and so the config path. The SQL store is
    /// reached through [`AppState::repo`].
    pub root: Arc<PathBuf>,
    /// The stores this process owns and writes: disk usage and remote
    /// media.
    pub app: DynAppRepo,
    /// The supervisor loop this server runs: whether a sync is running,
    /// and the store intent is written to.
    pub sync: supervisor::SyncControl,
    /// Fan-out channel for everything that changes in the data root — the
    /// config, the loop's store (`system/supervisor.sqlite`), the
    /// component store — plus a heartbeat, so a client can tell an idle
    /// stream from a dead one.
    /// `GET /api/sync/stream` pushes it over SSE.
    pub root_tx: watch::RootTx,
    /// The chains of the requests logged since the watch last sent a
    /// frame for the server's own log (`loop_guard`). The watch started
    /// for this root holds the same one.
    pub echoes: loop_guard::Echoes,
    /// The configured applets: their components, their gallery
    /// entries, the module store behind `/modules/`, and the
    /// supervisor behind `/applet/`. Empty when the config declares none,
    /// which is the state every data root starts in.
    pub applets: Arc<applets::AppletRegistry>,
    /// The per-process API token every request must carry. Minted at
    /// startup and published to `<root>/system/api-token`; see
    /// [`crate::auth`] for the scheme and why it exists.
    pub api_token: ApiToken,
    /// Who may frame the app page (`$DATALIB_FRAME_ANCESTORS`); nobody,
    /// unless whoever started the server says so.
    pub frame_ancestors: FrameAncestors,
    /// The `Host` names the server answers to besides the loopback ones
    /// when a request carries no token (`$DATALIB_ALLOWED_HOSTS`); see
    /// [`crate::allowed_hosts`].
    pub allowed_hosts: AllowedHosts,
    /// Whether the library is served read-only (`--read-only`); see
    /// [`crate::read_only`].
    pub read_only: ReadOnly,
    /// Bytes on disk, over time. A background task folds what it finds in
    /// here so `GET /api/pipeline/storage` reads a snapshot rather than
    /// walking the disk per open tab. See [`crate::usage`].
    pub usage: Arc<usage::UsageMonitor>,
    /// The OpenStreetMap tiles the places map drew (`map_tiles/`).
    pub map_tiles: map_tiles::MapTiles,
    /// The stores under the root a newer line of datalib wrote, found at
    /// boot. Non-empty means this server runs only to say so: no app
    /// store is open, no loop runs, and `app_ready` is false
    /// (`datalib_store_meta::guard`).
    pub newer_root: Vec<datalib_store_meta::NewerBuild>,
    /// Fired when the server starts shutting down; see [`ShuttingDown`].
    pub shutting_down: ShuttingDown,
}

/// Set when the server begins shutting down. Graceful
/// shutdown waits for every response to finish, and a response that
/// never ends on its own — the `/api/sync/stream` tail every open tab
/// holds — ends on this instead, so the wait is over in milliseconds
/// and the applets and the loop's steps get stopped properly.
#[derive(Clone)]
pub struct ShuttingDown(Arc<tokio::sync::watch::Sender<bool>>);

impl Default for ShuttingDown {
    fn default() -> Self {
        Self(Arc::new(tokio::sync::watch::channel(false).0))
    }
}

impl ShuttingDown {
    pub fn fire(&self) {
        self.0.send_replace(true);
    }

    /// Resolves once [`Self::fire`] has been called, however long before.
    pub fn fired(&self) -> impl std::future::Future<Output = ()> + Send + 'static {
        let mut rx = self.0.subscribe();
        async move {
            let _ = rx.wait_for(|down| *down).await;
        }
    }
}

impl AppState {
    /// `<root>/config.toml`. Keeping the config inside the root is what lets
    /// the app bootstrap from an empty directory with no external
    /// `~/.config` file.
    pub fn config_path(&self) -> PathBuf {
        datalib_config::root_config_path(&self.root)
    }
}

#[derive(Debug, Serialize)]
pub struct Health {
    pub ok: bool,
    pub version: &'static str,
    /// This launch's row in the run store's `processes`, so the log
    /// panel can open on the server serving the page; `None` when the
    /// store could not be opened and nothing is being recorded.
    pub process_id: Option<String>,
    pub root: String,
    pub root_exists: bool,
    /// Where this server published its API token. Surfaced so the UI
    /// can tell a coding agent where to read it (see `handoff.ts`);
    /// reaching this response already required holding the token.
    pub token_file: String,
    /// The library's id (`library_id`), which a copied `datalib:` link
    /// carries. `None` only for a state no boot built.
    pub library_id: Option<String>,
    /// A latchkey run from a person's terminal signs in to `~/.latchkey`,
    /// not this library, so the wizard offers no command to run.
    pub protected_library: bool,
    /// The server answers only reads (`crate::read_only`), so the UI shows
    /// no control that writes.
    pub read_only: bool,
}

fn protected_library() -> bool {
    std::env::var_os(datalib_env::DATALIB_PROTECTED_LIBRARY).is_some()
}

/// The web view's disk cache is outside the protected folder, and a
/// response can hold what the folder guards: a document, a search's rows.
/// `/assets/` is the app's own code, built into this binary, and nothing
/// else is known to hold no library data.
pub fn keep_off_disk(routes: Router) -> Router {
    routes.layer(axum::middleware::from_fn(
        |request: axum::extract::Request, next: axum::middleware::Next| async move {
            let is_app_code = request.uri().path().starts_with("/assets/");
            let mut response = next.run(request).await;
            if !is_app_code {
                response.headers_mut().insert(
                    axum::http::header::CACHE_CONTROL,
                    axum::http::HeaderValue::from_static("no-store"),
                );
            }
            response
        },
    ))
}

pub fn router(state: AppState) -> Router {
    let routes = routes(state);
    if protected_library() {
        keep_off_disk(routes)
    } else {
        routes
    }
}

fn routes(state: AppState) -> Router {
    // Cloned out before `state` is moved into `with_state` below.
    let gate = state.api_token.clone();
    let allowed_hosts = state.allowed_hosts.clone();
    let echoes = state.echoes.clone();
    let read_only = state.read_only;
    let routes = Router::new()
        .route("/api/health", get(health))
        .route("/api/config", get(get_config).put(put_config))
        .route("/api/config/check", post(check_config))
        .route("/api/config/scaffold", get(config_scaffold))
        .route("/api/config/init", post(init_config))
        // Credentials and connection testing for the Add-a-source
        // wizard: `connect.rs` runs latchkey, `probe.rs` the step
        // program's probe.
        .route("/api/latchkey/{service}", get(connect::get_service))
        .route(
            "/api/latchkey/{service}/connect",
            post(connect::start_connect),
        )
        .route(
            "/api/latchkey/{service}/credential",
            post(connect::set_credential),
        )
        .route(
            "/api/latchkey/{service}/oauth_client",
            post(connect::set_oauth_client),
        )
        .route(
            "/api/latchkey/connect/{id}/status",
            get(connect::connect_status),
        )
        .route("/api/packages", get(packages::list))
        .route("/api/packages/lookup", post(packages::lookup))
        .route("/api/packages/fetch", post(packages::fetch))
        .route("/api/probe", post(probe::start_probe))
        .route("/api/probe/{id}", get(probe::probe_status))
        .route("/api/dag", get(get_dag))
        .route("/api/manage/rows", get(manage::get_manage_rows))
        .route(
            "/api/manage/rows/refresh",
            post(manage::refresh_manage_rows),
        )
        .route("/api/entities", post(manage::post_entities))
        // Prometheus's own path, so a scrape config needs nothing but the
        // address and the token.
        .route("/metrics", get(prometheus::get_metrics))
        .route(
            "/api/manage/groups/{id}/dashboard",
            get(manage::get_dashboard),
        )
        .route("/api/lib/{name}", get(get_lib).put(put_lib))
        .route("/api/lib/{name}/rename", post(rename_lib))
        .route("/api/sync/sources", get(sync_sources))
        .route("/api/pipeline/storage", get(pipeline_storage))
        .route(
            "/api/pipeline/storage/refresh",
            post(pipeline_storage_refresh),
        )
        .route("/api/pipeline/disk", get(pipeline_disk))
        .route("/api/pipeline/model_starts", get(pipeline_model_starts))
        .route("/api/pipeline/history", get(history::tree_history))
        .route("/api/requests", get(requests_list).post(request_open))
        .route("/api/requests/{id}", get(request_progress::get))
        .route("/api/requests/{id}/stop", post(request_stop))
        .route("/api/steps/{id}/turn_off", post(step_turn_off))
        .route("/api/steps/{id}/turn_on", post(step_turn_on))
        .route("/api/reset", post(reset_steps))
        .route("/api/purge", post(purge_groups))
        .route("/api/compact", post(compact))
        .route("/api/runs", get(runs_list))
        .route("/api/processes", get(processes_list))
        .route("/api/log/{seq}", get(log_line))
        .route("/api/runs/{run}/steps", get(run_steps))
        .route("/api/runs/{run}/invocations", get(run_invocations))
        .route("/api/runs/{run}/log", get(run_log))
        .route("/api/log", get(log_lines))
        .route("/api/log/keys", get(log_keys))
        .route("/api/log/values", get(log_values))
        .route("/api/ui/events", post(ui_events::post_events))
        .route(
            "/api/ui/state/{name}",
            get(ui_state::get_state).put(ui_state::put_state),
        )
        .route("/api/sync/stream", get(sync_stream))
        .route("/api/frontend", get(get_frontend))
        // What a person let a document load (remote_media.rs): the
        // allow-list, and which of a document's references it covers.
        .route(
            "/api/remote_media/allow",
            get(remote_media::list_allows).post(remote_media::post_allow),
        )
        .route(
            "/api/remote_media/allow/{allow_uuid}",
            axum::routing::delete(remote_media::delete_allow),
        )
        .route("/api/remote_media/check", post(remote_media::check))
        // The places map's basemap: its settings, and one OpenStreetMap
        // tile as the store keeps it (map_tiles/).
        .route(
            "/api/map_tiles",
            get(map_tiles::get_settings).put(map_tiles::put_settings),
        )
        .route(
            "/api/map_tiles/tiles",
            axum::routing::delete(map_tiles::delete_tiles),
        )
        .route("/api/map_tiles/{z}/{x}/{y}", get(map_tiles::get_tile))
        // Which keys a document names hold bytes (data.rs).
        .route("/api/data/held", post(data::post_held))
        // Component code, addressed by content. Flat across every
        // namespace, so byte-identical components resolve to one URL
        // and the browser evaluates them once. See frontend.rs.
        .route("/modules/{hash}", get(get_module))
        // The applet proxy. `{*rest}` keeps the whole remaining path,
        // which the applet sees verbatim.
        .route("/applet/{id}/{*rest}", any(proxy_applet))
        .route("/applet/{id}/", any(proxy_applet_root))
        .route("/applet/{id}", any(proxy_applet_root))
        // Everything above answers this site alone. What is below may be
        // linked to from anywhere, so it must only read and must run nothing.
        .route_layer(axum::middleware::from_fn(auth::only_from_this_site))
        .route("/agent/cards.md", get(agent_cards_guide))
        .route("/agent/config.md", get(agent_config_guide))
        // The pre-split guide URL; wayfinders copied before the split
        // may still reference it.
        .route(
            "/agent.md",
            get(|| async { axum::response::Redirect::permanent("/agent/cards.md") }),
        )
        // What a step keeps, by the address a page links it with
        // (data.rs): its blob store's rows, and nothing else of the step.
        // Served sandboxed, and one document kept as data can link another.
        .route(
            "/data/{group}/{function}/{kind}/{*rest}",
            get(data::get_data),
        );
    // Last, so it covers every route above. The SPA fallback below only
    // serves the UI's own files.
    let routes = if read_only.is_on() {
        routes.route_layer(axum::middleware::from_fn(read_only::only_reads))
    } else {
        routes
    };
    routes
        // SPA fallback — anything not matched above is served from the
        // embedded Vite bundle. Client-side routing turns unknown paths
        // into `index.html`.
        .fallback(embed::serve_ui)
        .with_state(state)
        // Outermost, so it covers every route plus the SPA fallback and the
        // static mount. There is deliberately no CORS layer: with
        // the token gate in front a cross-origin page cannot get a usable
        // response anyway, and nothing in-tree needs cross-origin access.
        .layer(axum::middleware::from_fn_with_state(
            gate.clone(),
            auth::require_token,
        ))
        .layer(axum::middleware::from_fn_with_state(
            (allowed_hosts, gate),
            allowed_hosts::only_allowed_hosts,
        ))
        // Outside both gates, so a refused request is logged too.
        .layer(axum::middleware::from_fn_with_state(
            echoes,
            request_log::record,
        ))
        .layer(axum::middleware::from_fn(send_no_referrer))
}

/// A link in a rendered message leads to its sender's site, and a
/// `Referer` would tell that site the app's address and that the message
/// was opened. Set on every response, so a page an applet answers or the
/// desktop shell loads carries it too.
async fn send_no_referrer(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response<Body> {
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        axum::http::HeaderValue::from_static("no-referrer"),
    );
    response
}

async fn health(State(s): State<AppState>) -> Json<Health> {
    Json(Health {
        ok: true,
        version: env!("CARGO_PKG_VERSION"),
        process_id: crate::logging::process_id(),
        root: s.root.display().to_string(),
        root_exists: s.root.exists(),
        token_file: s.api_token.token_file().display().to_string(),
        library_id: crate::library_id::read(&s.root).ok().flatten(),
        protected_library: protected_library(),
        read_only: s.read_only.is_on(),
    })
}

// Applets

/// The frontend as the UI consumes it: every namespace the store found
/// — `user` plus one per applet — and the applets whose write failed.
/// A broken applet is named rather than merely absent, since an empty
/// gallery looks the same as a config that never saved.
async fn get_frontend(State(s): State<AppState>) -> Json<applets::FrontendView> {
    // A read. The applet list is the registry's business: a saved config
    // reconciles it in the writer, a hand edit through the watcher. What a
    // read still checks is the store's own files — a `PUT /api/lib`, a
    // file dropped in by hand — which costs a `stat` and restarts nothing.
    // That it reads the store is why `crate::watch` must not treat a read
    // as a change.
    let registry = s.applets.clone();
    let _ = tokio::task::spawn_blocking(move || registry.rescan_if_store_changed()).await;
    Json(s.applets.frontend_view())
}

/// The registry reconciles on the writer's thread, before the writer
/// answers, so the applets a saved config names are up by the time the
/// client hears the save succeeded.
async fn reload_applets(s: &AppState) {
    let registry = s.applets.clone();
    let _ = tokio::task::spawn_blocking(move || registry.reload()).await;
}

async fn get_module(
    State(s): State<AppState>,
    Path(hash): Path<String>,
) -> Result<Response<Body>, StatusCode> {
    let bytes = s
        .applets
        .read_component(&hash)
        .ok_or(StatusCode::NOT_FOUND)?;
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/javascript; charset=utf-8")
        .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
        .body(Body::from(bytes))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

async fn proxy_applet(
    State(s): State<AppState>,
    Path((id, rest)): Path<(String, String)>,
    req: axum::extract::Request,
) -> Response<Body> {
    // The extractor percent-decoded `rest`; put it back the way it came,
    // since the proxy writes the request line by hand.
    proxy_impl(s, id, format!("/{}", applets::encode_path(&rest)), req).await
}

async fn proxy_applet_root(
    State(s): State<AppState>,
    Path(id): Path<String>,
    req: axum::extract::Request,
) -> Response<Body> {
    proxy_impl(s, id, "/".to_string(), req).await
}

/// Forward to the applet, spawning it if this is the first request.
///
/// Runs on a blocking thread because the proxy is synchronous socket
/// I/O (see applets.rs for why there is no HTTP client crate here).
async fn proxy_impl(
    s: AppState,
    id: String,
    path: String,
    req: axum::extract::Request,
) -> Response<Body> {
    let method = req.method().to_string();
    let query = req
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    // Carry the caller's content type through. Inventing one would
    // mislabel any non-JSON body, and this route accepts any method.
    let content_type = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let body = match axum::body::to_bytes(req.into_body(), 8 * 1024 * 1024).await {
        Ok(b) => b.to_vec(),
        Err(e) => return applet_error(StatusCode::BAD_REQUEST, &format!("read body: {e}")),
    };
    let target = format!("{path}{query}");
    let registry = s.applets.clone();
    // Dropped with this handler when the browser gives the request up
    // (a search typed past): the applet sees its connection close and
    // stops. The blocking thread below would otherwise wait it out.
    let hangup = applets::Hangup::default();
    let _hang_up_if_dropped = applets::HangUpOnDrop(hangup.clone());
    let result = tokio::task::spawn_blocking(move || {
        // A read: the applet is there or it is not. A config change
        // reaches the registry through its writers or the watcher.
        registry.proxy(
            &id,
            &method,
            &target,
            content_type.as_deref(),
            &body,
            &hangup,
        )
    })
    .await;
    match result {
        Ok(Ok(r)) => proxied_response(r),
        // The applet is configured but not answering. Hand the card
        // the reason rather than an empty body it would render as "no
        // data" — the same instinct as a failed step's last stderr
        // lines becoming its error message.
        Ok(Err(applets::ProxyError::TimedOut(e))) => applet_error(StatusCode::GATEWAY_TIMEOUT, &e),
        Ok(Err(applets::ProxyError::Failed(e))) => applet_error(StatusCode::BAD_GATEWAY, &e),
        Ok(Err(e @ applets::ProxyError::NoSuchApplet { .. })) => no_such_applet(&e),
        Err(e) => applet_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("proxy task: {e}"),
        ),
    }
}

/// An applet's answer, as the browser gets it. What an applet serves is
/// data, written by whoever wrote the applet or sent what it reads, and
/// must not run in the app's origin, where it would hold the session.
fn proxied_response(r: applets::ProxyResponse) -> Response<Body> {
    let mut resp = Response::new(Body::from(r.body));
    *resp.status_mut() = StatusCode::from_u16(r.status).unwrap_or(StatusCode::BAD_GATEWAY);
    embed::set_data_headers(resp.headers_mut(), &r.content_type);
    resp.extensions_mut().insert(request_log::AppletWork {
        rows_read: r.rows_read,
        sql_work: r.sql_work,
    });
    resp
}

fn no_such_applet(e: &applets::ProxyError) -> Response<Body> {
    let applets::ProxyError::NoSuchApplet { configured, .. } = e else {
        unreachable!("called only with NoSuchApplet")
    };
    let msg = e.to_string();
    tracing::warn!("applet proxy: {msg}");
    Response::builder()
        .status(StatusCode::BAD_GATEWAY)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            serde_json::json!({ "error": msg, "applets": configured }).to_string(),
        ))
        .expect("static response builds")
}

fn applet_error(status: StatusCode, msg: &str) -> Response<Body> {
    tracing::warn!("applet proxy: {msg}");
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::json!({ "error": msg }).to_string()))
        .expect("static response builds")
}

// --- Authoring the `user` namespace ----------------------------------------

#[derive(Debug, Deserialize)]
pub struct PutLibRequest {
    pub source: String,
    /// Gallery description. Omitted = keep what is stored; empty
    /// string = clear.
    #[serde(default)]
    pub description: Option<String>,
    /// Human-readable display name, same keep/clear semantics.
    #[serde(default)]
    pub title: Option<String>,
    /// Arguments the gallery entry should pass, as JSON values. This is
    /// what lets an authored component appear in the gallery *with*
    /// arguments.
    #[serde(default)]
    pub component_args: Option<Vec<serde_json::Value>>,
    /// The icon the layouts draw beside the card's name (see
    /// `frontend::Meta`), same keep/clear semantics as `title`.
    #[serde(default)]
    pub icon: Option<String>,
    /// Whether the gallery lists it under "Developer tools" (see
    /// `frontend::Meta`). Omitted = keep what is stored.
    #[serde(default)]
    pub dev_tool: Option<bool>,
}

/// What a write returns: the name, the content hash, and the metadata
/// document as stored.
#[derive(Debug, Serialize)]
pub struct LibEntry {
    pub name: String,
    pub hash: String,
    pub meta: frontend::Meta,
}

/// `GET /api/lib/{name}` — the source behind `comp.user.{name}`.
///
/// A convenience for an agent about to edit a component: the store
/// addresses code by hash, and this resolves the name for you.
async fn get_lib(
    State(s): State<AppState>,
    Path(name): Path<String>,
) -> Result<
    (
        StatusCode,
        [(axum::http::HeaderName, &'static str); 1],
        String,
    ),
    StatusCode,
> {
    if !frontend::valid_name(&name) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let store = frontend::FrontendStore::scan(&s.root);
    let ns = store
        .view()
        .get(datalib_config::RESERVED_APPLET_ID)
        .ok_or(StatusCode::NOT_FOUND)?;
    let hash = match ns.entries.get(&name) {
        Some(frontend::Meta::Component { component_hash, .. }) => component_hash.clone(),
        // A tombstone is not a component; the caller should follow it.
        Some(frontend::Meta::Renamed { .. }) | None => return Err(StatusCode::NOT_FOUND),
    };
    let bytes = store.read_component(&hash).ok_or(StatusCode::NOT_FOUND)?;
    let body = String::from_utf8(bytes).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok((
        StatusCode::OK,
        [(
            axum::http::header::CONTENT_TYPE,
            "text/javascript; charset=utf-8",
        )],
        body,
    ))
}

async fn put_lib(
    State(s): State<AppState>,
    Path(name): Path<String>,
    Json(req): Json<PutLibRequest>,
) -> Result<Json<LibEntry>, StatusCode> {
    if !frontend::valid_name(&name) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let dir = frontend::frontend_dir(&s.root).join(datalib_config::RESERVED_APPLET_ID);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        tracing::error!("put_lib: mkdir {}: {e}", dir.display());
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }

    let hash = frontend::component_hash(req.source.as_bytes());
    let js = dir.join(format!("{hash}.js"));
    // Content-addressed: identical source is already the right file.
    if !js.exists() {
        if let Err(e) = std::fs::write(&js, req.source.as_bytes()) {
            tracing::error!("put_lib: write {}: {e}", js.display());
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    }

    // Absent title/description keep whatever is stored (so a plain
    // source re-PUT doesn't wipe them); an empty string clears.
    let prior = read_user_meta(&dir, &name);
    let merge = |req_field: Option<String>, stored: Option<String>| match req_field {
        None => stored,
        Some(v) if v.trim().is_empty() => None,
        Some(v) => Some(v),
    };
    let (prior_title, prior_desc, prior_args, prior_icon, prior_dev_tool) = match prior {
        Some(frontend::Meta::Component {
            title,
            description,
            component_args,
            icon,
            dev_tool,
            ..
        }) => (
            Some(title),
            Some(description),
            Some(component_args),
            icon,
            dev_tool,
        ),
        _ => (None, None, None, None, false),
    };
    let meta = frontend::Meta::Component {
        title: merge(req.title, prior_title).unwrap_or_default(),
        description: merge(req.description, prior_desc).unwrap_or_default(),
        component_hash: hash.clone(),
        component_args: req.component_args.or(prior_args).unwrap_or_default(),
        icon: merge(req.icon, prior_icon),
        dev_tool: req.dev_tool.unwrap_or(prior_dev_tool),
        // Only an applet answers for a kind of name.
        serves: Vec::new(),
    };
    // Writing the metadata also retires any tombstone at this name: the
    // name holds a real component again.
    let meta_path = dir.join(format!("{name}.json"));
    match serde_json::to_string_pretty(&meta) {
        Ok(text) => {
            if let Err(e) = std::fs::write(&meta_path, text) {
                tracing::error!("put_lib: meta {}: {e}", meta_path.display());
                return Err(StatusCode::INTERNAL_SERVER_ERROR);
            }
        }
        Err(e) => {
            tracing::error!("put_lib: encode meta {name}: {e}");
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    }
    Ok(Json(LibEntry { name, hash, meta }))
}

fn read_user_meta(dir: &std::path::Path, name: &str) -> Option<frontend::Meta> {
    let text = std::fs::read_to_string(dir.join(format!("{name}.json"))).ok()?;
    serde_json::from_str(&text).ok()
}

#[derive(Debug, Deserialize)]
pub struct RenameLibRequest {
    pub new_name: String,
}

/// `POST /api/lib/{name}/rename` — move a component to a new name,
/// leaving `{"renamed_to": …}` behind so cards still saying
/// `comp.user.{name}(…)` can follow. This is how an agent gives a
/// placeholder its formal name once the component works.
async fn rename_lib(
    State(s): State<AppState>,
    Path(name): Path<String>,
    Json(req): Json<RenameLibRequest>,
) -> Result<Json<LibEntry>, StatusCode> {
    let new_name = req.new_name;
    if !frontend::valid_name(&name) || !frontend::valid_name(&new_name) {
        return Err(StatusCode::BAD_REQUEST);
    }
    if name == new_name {
        return Err(StatusCode::BAD_REQUEST);
    }
    let dir = frontend::frontend_dir(&s.root).join(datalib_config::RESERVED_APPLET_ID);
    let meta = match read_user_meta(&dir, &name) {
        Some(m @ frontend::Meta::Component { .. }) => m,
        _ => return Err(StatusCode::NOT_FOUND),
    };
    if read_user_meta(&dir, &new_name).is_some() {
        return Err(StatusCode::CONFLICT);
    }

    let target = dir.join(format!("{new_name}.json"));
    let encoded = serde_json::to_string_pretty(&meta).map_err(|e| {
        tracing::error!("rename_lib: encode {new_name}: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    if let Err(e) = std::fs::write(&target, encoded) {
        tracing::error!("rename_lib: write {}: {e}", target.display());
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    // The tombstone replaces the old document, so the old name resolves
    // to a redirect rather than to code. `component_hash` is untouched:
    // both names point at the same bytes until cards catch up.
    let tomb = frontend::Meta::Renamed {
        renamed_to: new_name.clone(),
    };
    let tomb_path = dir.join(format!("{name}.json"));
    match serde_json::to_string_pretty(&tomb) {
        Ok(text) => {
            if let Err(e) = std::fs::write(&tomb_path, text) {
                tracing::error!("rename_lib: tombstone {}: {e}", tomb_path.display());
                return Err(StatusCode::INTERNAL_SERVER_ERROR);
            }
        }
        Err(e) => {
            tracing::error!("rename_lib: encode tombstone {name}: {e}");
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    }
    let hash = match &meta {
        frontend::Meta::Component { component_hash, .. } => component_hash.clone(),
        frontend::Meta::Renamed { .. } => String::new(),
    };
    Ok(Json(LibEntry {
        name: new_name,
        hash,
        meta,
    }))
}

fn markdown_doc(
    body: &'static str,
) -> (
    StatusCode,
    [(axum::http::HeaderName, &'static str); 1],
    &'static str,
) {
    (
        StatusCode::OK,
        [(
            axum::http::header::CONTENT_TYPE,
            "text/markdown; charset=utf-8",
        )],
        body,
    )
}

async fn agent_cards_guide() -> (
    StatusCode,
    [(axum::http::HeaderName, &'static str); 1],
    &'static str,
) {
    markdown_doc(include_str!("agent_cards_guide.md"))
}

async fn agent_config_guide() -> (
    StatusCode,
    [(axum::http::HeaderName, &'static str); 1],
    &'static str,
) {
    markdown_doc(include_str!("agent_config_guide.md"))
}

/// One entry in `GET /api/sync/sources`. Derived from the config file
/// at the data root — the backend never persists this list to SQL. A
/// source is any step with no declared inputs (the thing a sync can
/// name), identified by its step id.
#[derive(Debug, Serialize)]
pub struct SourceInfo {
    pub id: String,
}

// --- Config / setup --------------------------------------------------------

fn load_dag_config(
    path: &std::path::Path,
) -> anyhow::Result<datalib_step_graph::config_check::ConfigCheck> {
    let (checked, _root) = datalib_step_graph::config_check::load_graded(path)?;
    Ok(checked)
}

/// The source step ids of a checked config: the steps with no declared
/// `inputs`, which is exactly what a sync can name. Their real input is
/// outside the DAG — a remote service, a user-staged tree.
fn source_ids(checked: &datalib_step_graph::config_check::ConfigCheck) -> Vec<String> {
    checked
        .graph
        .ids_without_inputs()
        .into_iter()
        .map(str::to_string)
        .collect()
}

/// The applet id that serves the grid, search and the document view.
pub(crate) const UNIFIED_GRID_AND_SEARCH_INDEX_APPLET: &str = "unified_grid_and_search_index";
/// The contacts app's applet id: its mount prefix, and the row whose
/// Browse opens its table.
pub(crate) const CONTACTS_APPLET: &str = "datalib_contacts";
/// The Annotations app, whose rows (labels and what is said) are its own.
pub(crate) const ANNOTATIONS_APPLET: &str = "datalib_annotations";

fn has_index(cfg: &datalib_config::DagConfig) -> bool {
    cfg.applets
        .iter()
        .any(|a| a.id == UNIFIED_GRID_AND_SEARCH_INDEX_APPLET)
}

fn configured_source_count(ids: &[String]) -> usize {
    let prefix = format!(
        "{}/",
        datalib_core::layout::UNIFIED_GRID_AND_SEARCH_INDEX_DIR
    );
    ids.iter().filter(|id| !id.starts_with(&prefix)).count()
}

#[derive(Debug, Serialize)]
pub struct ConfigResponse {
    /// Absolute path of `<root>/config.toml` — shown in the UI so the
    /// user knows exactly which file they're editing.
    pub path: String,
    /// Whether that file exists yet. `false` on a fresh data root.
    pub exists: bool,
    /// Raw config text (empty string when the file doesn't exist).
    pub text: String,
    /// Whether the file is a config at all — i.e. no diagnostic is
    /// `fatal`. Deliberately *not* "has no problems": a config with a
    /// rejected step still loads and the app still runs on it, which
    /// is the whole point of #209. Ask `diagnostics` for problems.
    pub parsed_ok: bool,
    /// The fatal diagnostic's message when `parsed_ok` is false, for
    /// callers that want one line rather than the list.
    pub error: Option<String>,
    /// Everything wrong with the file, worst first: what was dropped,
    /// why, and where. Empty for a clean config. This is what the UI
    /// renders — inline in the editor by `span`, and per-row in the
    /// pipeline table by the entry's `id`.
    pub diagnostics: Vec<datalib_config::Diagnostic>,
    /// Whether the app can open on this root at all. False when the file
    /// is not a config, or when the root was written by a newer datalib
    /// (`newer_root` says which stores), which gets a screen of its own
    /// because there is nothing to edit.
    pub app_ready: bool,
    /// Whether the config declares a usable `unified_grid_and_search_index`
    /// applet, which serves the Library tree, search and documents. Without
    /// it the app opens all the same, on what this server answers itself:
    /// the sources, their syncs, the logs and the config.
    pub has_index: bool,
    /// Set when this build must not touch the root: the stores a newer
    /// line of datalib wrote, and both versions. The UI shows these
    /// instead of the app.
    pub newer_root: Option<NewerRoot>,
    /// Number of data sources the user has configured (0 when the
    /// config is missing or invalid). See [`configured_source_count`]
    /// for why this is not simply the number of steps with no declared
    /// inputs.
    pub source_count: usize,
    /// How the user should invoke the latchkey CLI on this install: the
    /// bundled launcher's absolute path when running from the packaged app,
    /// else `npx -y latchkey@<pin>`. The Setup UI splices it into its
    /// copy-pasteable snippets.
    pub latchkey_cli: String,
    /// The launch's upgrade: the steps the loop runs `--prepare` for, and
    /// the ones whose `--prepare` reported `needs_rerun`, which the loop
    /// runs before the upgrade is over.
    pub upgrade: UpgradeView,
    /// The newest "Compact the library" since this server started, while
    /// it runs and after: how each step it runs with `--compact` or
    /// `--collect` stands.
    pub compaction: Option<supervisor::Compaction>,
}

/// `dag/README.md` §"Upgrading a root", as the page needs it.
#[derive(Debug, Clone, Default, Serialize)]
pub struct UpgradeView {
    #[serde(flatten)]
    pub pass: supervisor::Upgrade,
    /// The steps whose `--prepare` reported `needs_rerun` and have not run
    /// since (`round::rerun_offer`). Empty while the pass runs: the loop
    /// runs them after it.
    pub rerender: Vec<String>,
}

/// A root this build refuses, for the UI: what wrote it, what this is.
#[derive(Debug, Clone, Serialize)]
pub struct NewerRoot {
    pub running: String,
    pub stores: Vec<NewerStore>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NewerStore {
    /// Root-relative where it can be, so the screen reads as a list of
    /// sources rather than of absolute paths.
    pub store: String,
    pub wrote: String,
}

impl NewerRoot {
    pub fn from_refusals(
        root: &std::path::Path,
        refused: &[datalib_store_meta::NewerBuild],
    ) -> Option<Self> {
        if refused.is_empty() {
            return None;
        }
        Some(Self {
            running: datalib_runtime::build_id::DATALIB_VERSION.to_string(),
            stores: refused
                .iter()
                .map(|n| NewerStore {
                    store: n
                        .store
                        .strip_prefix(root)
                        .unwrap_or(&n.store)
                        .display()
                        .to_string(),
                    wrote: n.wrote.clone(),
                })
                .collect(),
        })
    }
}

async fn get_config(State(s): State<AppState>) -> Json<ConfigResponse> {
    let path = s.config_path();
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    // An unreadable file is the only thing that leaves us with nothing
    // to say; a *bad* one has diagnostics, which is the interesting
    // case and the one the UI acts on.
    let checked = load_dag_config(&path).ok();
    let newer_root = NewerRoot::from_refusals(&s.root, &s.newer_root);
    let has_index = checked.as_ref().is_some_and(|c| has_index(&c.cfg));
    let (parsed_ok, error, source_count, diagnostics, app_ready) = match &checked {
        Some(c) => (
            !c.is_fatal(),
            c.diagnostics
                .iter()
                .find(|d| d.severity == datalib_config::Severity::Fatal)
                .map(|d| d.describe()),
            configured_source_count(&source_ids(c)),
            c.diagnostics.clone(),
            !c.is_fatal() && newer_root.is_none(),
        ),
        None => (false, None, 0, Vec::new(), false),
    };
    let pass = s.sync.upgrade().await.unwrap_or_else(|e| {
        tracing::warn!("config: could not read the prepare pass: {e:#}");
        Default::default()
    });
    let compaction = s.sync.compaction().await.unwrap_or_else(|e| {
        tracing::warn!("config: could not read the compaction: {e:#}");
        None
    });
    let rerender = match &checked {
        Some(c) if !pass.migrating => rerun_offer(&c.graph, &s.sync).await,
        _ => Vec::new(),
    };
    Json(ConfigResponse {
        exists: path.exists(),
        path: path.display().to_string(),
        text,
        parsed_ok,
        error,
        diagnostics,
        app_ready,
        has_index,
        newer_root,
        source_count,
        latchkey_cli: datalib_core::node_runtime::latchkey_cli_hint(),
        upgrade: UpgradeView { pass, rerender },
        compaction,
    })
}

async fn rerun_offer(
    graph: &datalib_step_graph::Graph,
    sync: &supervisor::SyncControl,
) -> Vec<String> {
    let record = match sync.supervisor_store().await {
        Ok(store) => store.load_state().await,
        Err(e) => Err(e),
    };
    match record {
        Ok(record) => record.rerun_offer(graph.ids()),
        Err(e) => {
            tracing::warn!(
                "could not read the loop's record, so nothing is offered to re-render: {e:#}"
            );
            Vec::new()
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct PutConfigRequest {
    pub text: String,
}

/// What `PUT /api/config` did, and what `POST /api/config/check` would
/// do — one type, because they answer the same question and only one of
/// them also writes.
#[derive(Debug, Serialize)]
pub struct ConfigCheckResponse {
    /// Whether this text is acceptable — and, for the PUT, whether it
    /// was written. True only when every entry loads and every built-in
    /// step's params are ones a sync would accept; a warning (advice
    /// about a config that runs exactly as written) does not make it
    /// false. See `put_config` for why this door is stricter than the
    /// loader.
    pub ok: bool,
    /// The first diagnostic, for a caller that wants one line.
    pub error: Option<String>,
    /// Every problem, so an editor can show them all at once instead of
    /// one save per typo.
    pub diagnostics: Vec<datalib_config::Diagnostic>,
    pub source_count: usize,
}

async fn check_config(
    State(s): State<AppState>,
    Json(req): Json<PutConfigRequest>,
) -> Json<ConfigCheckResponse> {
    Json(full_verdict(&s.root, &req.text).await)
}

/// [`config_verdict`], with each step whose program takes `--check` run
/// with `--check` appended on its params ([`params_check`]): a step that
/// would refuse them is reported against its line like any other problem,
/// and the text is not written; a warning it prints is reported and the
/// text is written.
async fn full_verdict(root: &std::path::Path, text: &str) -> ConfigCheckResponse {
    let mut verdict = config_verdict(text);
    if datalib_step_graph::config_check::check_text(text).is_fatal() {
        return verdict;
    }
    let asked = params_check::params_check(root, text).await;
    if let Some(refusal) = asked.iter().find(|d| d.severity.drops_the_entry()) {
        verdict.ok = false;
        if verdict.error.is_none() {
            verdict.error = Some(refusal.describe());
        }
    }
    verdict.diagnostics.extend(asked);
    verdict
}

fn config_verdict(text: &str) -> ConfigCheckResponse {
    let checked = datalib_step_graph::config_check::check_text(text);
    ConfigCheckResponse {
        ok: checked.nothing_dropped(),
        error: checked.diagnostics.first().map(|d| d.describe()),
        source_count: configured_source_count(&source_ids(&checked)),
        diagnostics: checked.diagnostics,
    }
}

/// `PUT /api/config` — validate then atomically write.
///
/// **This door is stricter than the loader, deliberately.** The loader
/// tolerates a config with a broken entry because it has to: the file is
/// already on disk and refusing to load it would cost the user their whole
/// app. A PUT is a different situation — the caller is holding the text and
/// can fix it now — so nothing that drops an entry is written. A warning is
/// returned and the file is written anyway: it changes nothing about what
/// runs, and refusing it would make the editor unable to save a config the
/// app is happily running on. A built-in step whose params a sync would
/// refuse is refused here too ([`params_check`]), for the same reason.
///
/// Every diagnostic comes back, not just the first, so a caller fixing a
/// config needs one round-trip rather than one per mistake. Writes via a
/// sibling `.tmp` + `rename`, so a rejected or half-written config never
/// clobbers the existing one; only genuine I/O failures are 5xx.
async fn put_config(
    State(s): State<AppState>,
    Json(req): Json<PutConfigRequest>,
) -> Result<Json<ConfigCheckResponse>, StatusCode> {
    let path = s.config_path();

    // Validate the submitted text before it touches the filesystem, so
    // a rejected config never gets written even transiently. Text in a
    // shape the save will upgrade is judged as it will be written: the
    // loader refuses an old shape the upgrade turns into a good one.
    let mut verdict = full_verdict(&s.root, &req.text).await;
    if !verdict.ok {
        if let Some(upgraded) = config_upgrade::upgraded(&req.text) {
            let after = full_verdict(&s.root, &upgraded).await;
            if after.ok {
                verdict = after;
            }
        }
    }
    if !verdict.ok {
        return Ok(Json(verdict));
    }

    if let Some(parent) = path.parent() {
        datalib_core::layout::create_data_root(parent).map_err(|e| {
            tracing::error!("put_config: mkdir {}: {e}", parent.display());
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    }
    if let Err(e) = config_upgrade::save(&s.root, &req.text) {
        tracing::error!("put_config: write {}: {e}", path.display());
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    reload_applets(&s).await;
    Ok(Json(verdict))
}

/// What `POST /api/config/init` did.
#[derive(Debug, Serialize)]
pub struct InitConfigResponse {
    /// True when this call wrote the file. False when one was already
    /// there (its text comes back untouched) or when `error` says why
    /// initializing would be wrong.
    pub created: bool,
    /// Absolute path of `<root>/config.toml`, written or not.
    pub path: String,
    /// The config text now on disk — the scaffold we just wrote, the
    /// file that was already there, or empty when `error` is set.
    pub text: String,
    /// Why nothing was written, when that is a decision rather than an
    /// I/O failure (an I/O failure is a 5xx). Nothing sets it; it is
    /// kept so a refusal has somewhere to go without a new shape.
    pub error: Option<String>,
}

/// `POST /api/config/init` — initialize an empty data library: write the
/// starter `config.toml` into a root that has none.
///
/// Its own endpoint rather than the UI PUT-ing a scaffold back, because "only
/// if it isn't there yet" has to be decided where the file is: `create_new`
/// makes the check and the write one operation.
async fn init_config(State(s): State<AppState>) -> Result<Json<InitConfigResponse>, StatusCode> {
    let path = s.config_path();
    let created = crate::starter::write_starter_config(&s.root).map_err(|e| {
        tracing::error!("init_config: {}: {e}", path.display());
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    if created {
        reload_applets(&s).await;
    }
    Ok(Json(InitConfigResponse {
        created,
        path: path.display().to_string(),
        text: std::fs::read_to_string(&path).unwrap_or_default(),
        error: None,
    }))
}

async fn config_scaffold(State(s): State<AppState>) -> Json<ConfigResponse> {
    let path = s.config_path();
    Json(ConfigResponse {
        exists: path.exists(),
        path: path.display().to_string(),
        text: STARTER_CONFIG.to_string(),
        parsed_ok: true,
        error: None,
        // The scaffold is a constant this binary ships, and
        // `scaffold_is_valid` pins that it loads clean — so there is
        // nothing to report and nothing to block on. This endpoint
        // hands the UI *proposed* text, not the state of the root.
        diagnostics: Vec::new(),
        app_ready: true,
        has_index: true,
        newer_root: None,
        source_count: 0,
        latchkey_cli: datalib_core::node_runtime::latchkey_cli_hint(),
        upgrade: UpgradeView::default(),
        compaction: None,
    })
}

/// One step in `GET /api/dag`, in topological order.
#[derive(Debug, Serialize)]
pub struct DagStepInfo {
    pub id: String,
    /// The step's `command` as written.
    pub command: String,
    /// Declared input artifact patterns (may contain wildcards).
    pub inputs: Vec<String>,
    /// Declared output artifact paths.
    pub outputs: Vec<String>,
    /// Ids of the steps this one declares as inputs — the DAG edges.
    pub deps: Vec<String>,
    /// What this step did the last time a request reached it, from the
    /// runner's own state. `None` when it has never been reached.
    pub last_run: Option<DagStepRun>,
    /// What this step is doing, or did, for the syncs open now (with none
    /// open, the one `run` names): `running`, `succeeded`, `blocked`, …
    /// `None` when none of them has reached it.
    pub current_state: Option<String>,
    /// What the step's newest invocation has reported. `None` when it has
    /// reported nothing — which is not the same as zero, and should be
    /// drawn as a spinner rather than an empty bar.
    pub progress: Option<DagStepProgress>,
}

/// A step's live numbers and words, from `system/runs/runs.sqlite`.
#[derive(Debug, Clone, Serialize)]
pub struct DagStepProgress {
    /// The step's own words: "conversations.list", "3 of 9 channels".
    pub msg: Option<String>,
    /// Current value per metric series, keyed `name` or `name{labels}`
    /// (`rows_upserted_total{table=slack_messages}`). `done_total` and `queued` are
    /// the two the runner derives for a step that reports the simple
    /// `progress_length` / `progress_inc` form.
    pub metrics: std::collections::BTreeMap<String, i64>,
    /// `warn` and `error` log lines so far in its newest invocation.
    pub errors: i64,
    /// For a running step: seconds since any of its metrics last moved
    /// (since it started, if none ever did). Long means "not advancing";
    /// `log_age_secs` says whether it is at least still talking.
    pub progress_age_secs: Option<i64>,
    /// For a running step: seconds since it last logged a line.
    pub log_age_secs: Option<i64>,
    /// How fast the step's queues have been worked off lately, for an
    /// estimate of when they empty. `None` until a `queued` series has
    /// a sample.
    pub queue_drain: Option<manage::QueueDrain>,
    pub updated_at_utc: String,
}

pub(crate) fn series_key(name: &str, labels: &str) -> String {
    if labels.is_empty() {
        name.to_string()
    } else {
        format!("{name}{{{labels}}}")
    }
}

pub(crate) fn secs_between(earlier: &str, later: &str) -> Option<f64> {
    let a = datalib_time::parse_strict(earlier).ok()?.timestamp();
    let b = datalib_time::parse_strict(later).ok()?.timestamp();
    Some(b.duration_since(a).as_micros() as f64 / 1_000_000.0)
}

/// Each step's numbers in a snapshot, keyed by step, with ages and queue
/// drains derived as of `now` (UTC, ISO).
fn progress_by_step(
    snap: &datalib_runs::Snapshot,
    now: &str,
) -> std::collections::HashMap<String, DagStepProgress> {
    let mut by_step: std::collections::HashMap<String, DagStepProgress> = snap
        .steps
        .iter()
        .map(|p| {
            let running =
                datalib_runs::LiveState::parse(&p.state) == Some(datalib_runs::LiveState::Running);
            let last_move = snap
                .metrics
                .iter()
                .filter(|m| m.step == p.step)
                .map(|m| m.updated_at_utc.as_str())
                .max()
                .or(p.started_at_utc.as_deref());
            let age = |since: Option<&str>| {
                since
                    .filter(|_| running)
                    .and_then(|t| secs_between(t, now))
                    .map(|s| s.max(0.0) as i64)
            };
            (
                p.step.clone(),
                DagStepProgress {
                    msg: p.msg.clone(),
                    metrics: Default::default(),
                    errors: snap.errors.get(&p.step).copied().unwrap_or(0),
                    progress_age_secs: age(last_move),
                    log_age_secs: age(snap.last_log_at.get(&p.step).map(String::as_str)),
                    queue_drain: None,
                    updated_at_utc: p.updated_at_utc.clone(),
                },
            )
        })
        .collect();
    for m in &snap.metrics {
        if let Some(p) = by_step.get_mut(&m.step) {
            p.metrics.insert(series_key(&m.name, &m.labels), m.value);
        }
    }
    for st in &snap.steps {
        if let Some(p) = by_step.get_mut(&st.step) {
            let history: Vec<&datalib_runs::MetricSample> = snap
                .queue_history
                .iter()
                .filter(|m| m.step == st.step)
                .collect();
            p.queue_drain =
                manage::queue_drain(&history, &p.metrics, st.started_at_utc.as_deref(), now);
        }
    }
    by_step
}

fn now_utc() -> String {
    datalib_time::IsoOffsetTimestamp::now_local()
        .to_utc_and_offset()
        .0
}

/// A step's last outcome, from
/// `datalib_supervisor_store::record::LastInvocation`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DagStepRun {
    /// The sync it happened in — the first request its last invocation
    /// served, what to pass to `/api/runs/{run}/log` for its log. Empty
    /// for an outcome an older build recorded, which names no request.
    pub run_id: String,
    /// The invocation itself; empty for an outcome an older build
    /// recorded.
    pub invocation_id: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub status: String,
    pub attempts: u32,
    pub error: Option<String>,
}

impl From<&datalib_supervisor_store::record::LastInvocation> for DagStepRun {
    fn from(r: &datalib_supervisor_store::record::LastInvocation) -> Self {
        DagStepRun {
            run_id: r.requests.first().cloned().unwrap_or_default(),
            invocation_id: r.invocation_id.clone(),
            started_at: r.started_at.clone(),
            finished_at: r.finished_at.clone(),
            status: r.status.clone(),
            attempts: r.attempts,
            error: r.error.clone(),
        }
    }
}

/// The sync in flight — the oldest open request — or the one that closed
/// last. The app calls a request a run.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DagRunInfo {
    /// The request's id.
    pub run_id: String,
    pub started_at: String,
    /// `None` while the request is open.
    pub finished_at: Option<String>,
    /// True when a runner actually holds this root right now.
    pub live: bool,
}

#[derive(Debug, Serialize)]
pub struct DagResponse {
    pub ok: bool,
    pub error: Option<String>,
    pub steps: Vec<DagStepInfo>,
    /// `None` when nothing has ever been asked of this root.
    pub run: Option<DagRunInfo>,
}

/// The runner's own rows of what each step did and is doing, with
/// the run store's live numbers laid over it. What `GET /api/dag` and
/// `GET /api/manage/rows` both read.
pub struct DagSnapshot {
    /// The sync in flight, or the one that closed last. Absent on a root
    /// that has never synced, which is not an error.
    pub run: Option<DagRunInfo>,
    /// The requests open now: a step whose last invocation served one has
    /// run in this sync.
    pub open_requests: BTreeSet<String>,
    /// step id → what it is doing, or did, for the syncs open now (with
    /// none open, the one `run` names).
    pub states: std::collections::BTreeMap<String, String>,
    /// step id → its row in the loop's `steps` table: its state now, what
    /// it did the last time a request reached it, when it last succeeded.
    pub steps: std::collections::BTreeMap<String, datalib_supervisor_store::record::StepRow>,
    /// step id → what its newest invocation has reported.
    pub progress: std::collections::HashMap<String, DagStepProgress>,
    /// step id → the streaming processes of its last run that failed and
    /// were started again.
    pub failed_passes: std::collections::HashMap<String, manage::FailedPasses>,
    /// step id → the Items cell: what its store held the last time it
    /// counted, and the series behind that. Only render steps report it.
    pub items: std::collections::HashMap<String, datalib_columns::Timeseries>,
    /// step id → the Modal spend cell: what its Sandboxes cost over the
    /// runs the store keeps. Only a step that used Modal reports it.
    pub spend: std::collections::HashMap<String, datalib_columns::Timeseries>,
    /// step id → what its own queue still held when its last run ended.
    pub owed: std::collections::HashMap<String, manage::Owed>,
    /// How long each read took, for the line a slow Manage answer writes.
    pub took: SnapshotTimings,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SnapshotTimings {
    /// The loop's store, `system/supervisor.sqlite`.
    pub loop_store: std::time::Duration,
    /// The rest is the run store, `system/runs/runs.sqlite`: the newest
    /// invocations' progress, then the metrics behind failed passes, Items and
    /// what a step owes.
    pub run_progress: std::time::Duration,
    pub run_metrics: std::time::Duration,
}

/// An open request while nothing is running is one no loop is serving,
/// so `live` is [`supervisor::SyncControl::running`].
pub async fn dag_snapshot(
    root: &std::path::Path,
    sync: &supervisor::SyncControl,
) -> anyhow::Result<DagSnapshot> {
    let started = std::time::Instant::now();
    let loaded = match sync.supervisor_store().await {
        Ok(store) => record_and_requests(store).await,
        Err(e) => Err(e),
    };
    let (state, open, newest) = loaded.unwrap_or_else(|e| {
        tracing::warn!("could not read the loop's record, so nothing reads as run: {e:#}");
        Default::default()
    });
    let live = sync.running();
    let run = open.first().or(newest.as_ref()).map(|r| DagRunInfo {
        run_id: r.id.clone(),
        started_at: r.opened_at.clone(),
        finished_at: r.closed_at.clone(),
        live: live && r.closed_at.is_none(),
    });
    let open_requests: BTreeSet<String> = open.iter().map(|r| r.id.clone()).collect();
    // Every sync open now; with none, the one that closed last.
    let shown: BTreeSet<String> = match (&open_requests, &run) {
        (open, _) if !open.is_empty() => open.clone(),
        (_, Some(run)) => BTreeSet::from([run.run_id.clone()]),
        _ => BTreeSet::new(),
    };
    let states = states_for(&state, &shown);

    let loop_store = started.elapsed();
    let progress = live_progress(root).await?;
    let run_progress = started.elapsed() - loop_store;

    let failed_passes = manage::failed_passes_by_step(
        &datalib_runs::latest_metric(root, datalib_metrics::FAILED_PROCESSES).await?,
    );
    let (since, _) = datalib_time::IsoOffsetTimestamp::now_local()
        .bump_micros(-(manage::ITEMS_WINDOW.as_micros() as i64))
        .to_utc_and_offset();
    let items = manage::items_by_step(
        &datalib_runs::latest_metric(root, datalib_metrics::ITEMS).await?,
        &datalib_runs::latest_metric(root, datalib_metrics::DOCUMENTS).await?,
        &datalib_runs::metric_history(root, datalib_metrics::ITEMS, &since).await?,
    );
    let spend = manage::spend_by_step(
        &datalib_runs::metric_by_invocation(root, datalib_metrics::MODAL_COST).await?,
        &datalib_runs::metric_by_invocation(root, datalib_metrics::MODAL_SANDBOXES).await?,
        &datalib_runs::metric_by_invocation(root, datalib_metrics::MODAL_SANDBOX_SECONDS).await?,
    );
    let owed =
        manage::owed_by_step(&datalib_runs::latest_metric(root, datalib_metrics::OWED).await?);
    let took = SnapshotTimings {
        loop_store,
        run_progress,
        run_metrics: started.elapsed() - loop_store - run_progress,
    };

    Ok(DagSnapshot {
        run,
        open_requests,
        states,
        steps: state.steps,
        progress,
        failed_passes,
        items,
        spend,
        owed,
        took,
    })
}

/// The loop's record, the requests open now (oldest first), and the
/// newest closed one.
async fn record_and_requests(
    store: &datalib_supervisor_store::store::Store,
) -> anyhow::Result<(
    datalib_supervisor_store::record::LoopState,
    Vec<datalib_supervisor_store::store::RequestRow>,
    Option<datalib_supervisor_store::store::RequestRow>,
)> {
    let record = store.load_state().await?;
    let open = store.open_requests().await?;
    let newest = match open.is_empty() {
        true => store.recent_requests(1).await?.into_iter().next(),
        false => None,
    };
    Ok((record, open, newest))
}

/// What each step is doing, or last did, for the syncs in `requests` (the
/// open ones, or the one that closed last): running or blocked now, or how
/// its last outcome ended when that outcome was for one of them. A step
/// none of them has reached has no entry.
fn states_for(
    record: &datalib_supervisor_store::record::LoopState,
    requests: &BTreeSet<String>,
) -> std::collections::BTreeMap<String, String> {
    use datalib_supervisor_store::state::StateKind;
    record
        .steps
        .iter()
        .filter_map(|(id, st)| {
            let last = st.last_invocation.as_ref();
            let for_it = last.is_some_and(|l| l.requests.iter().any(|r| requests.contains(r)))
                || st.requests.iter().any(|r| requests.contains(r));
            if !for_it {
                return None;
            }
            let word = match st.state {
                Some(StateKind::Running) => "running".to_string(),
                Some(StateKind::Blocked) => "blocked".to_string(),
                _ => last.map(|l| l.status.clone()).filter(|s| !s.is_empty())?,
            };
            Some((id.clone(), word))
        })
        .collect()
}

/// What each step's newest invocation has reported.
async fn live_progress(
    root: &std::path::Path,
) -> anyhow::Result<std::collections::HashMap<String, DagStepProgress>> {
    let store = datalib_runs::snapshot(root).await?;
    Ok(progress_by_step(&store, &now_utc()))
}

/// `GET /api/dag` — the step DAG derived from the data root's config,
/// exactly as the runner would build it (same load → to_specs →
/// Graph::build chain), so the visualization can never drift from
/// execution. Steps come back in topological order.
async fn get_dag(State(s): State<AppState>) -> Result<Json<DagResponse>, Refusal> {
    let DagSnapshot {
        run,
        open_requests: _,
        states,
        steps: records,
        progress,
        failed_passes: _,
        items: _,
        spend: _,
        owed: _,
        took: _,
    } = dag_snapshot(&s.root, &s.sync).await.map_err(unread)?;

    let build = || -> anyhow::Result<Vec<DagStepInfo>> {
        let (cfg, _root) = datalib_config::load(&s.config_path())?;
        let commands: std::collections::HashMap<String, String> = cfg
            .steps
            .iter()
            .map(|e| (e.id.clone(), e.command.clone()))
            .collect();
        let specs = datalib_step_graph::config_check::to_specs(&cfg)?;
        let graph = datalib_step_graph::Graph::build(specs)?;
        Ok(graph
            .topo
            .iter()
            .map(|&i| {
                let sp = &graph.steps[i];
                DagStepInfo {
                    id: sp.id.clone(),
                    command: commands.get(&sp.id).cloned().unwrap_or_default(),
                    inputs: sp.inputs.iter().map(|a| a.as_str().to_string()).collect(),
                    outputs: vec![sp.output().as_str().to_string()],
                    deps: graph.deps[i]
                        .iter()
                        .map(|&d| graph.steps[d].id.clone())
                        .collect(),
                    last_run: records
                        .get(&sp.id)
                        .and_then(|r| r.last_invocation.as_ref())
                        .map(DagStepRun::from),
                    current_state: states.get(&sp.id).cloned(),
                    progress: progress.get(&sp.id).cloned(),
                }
            })
            .collect())
    };
    Ok(match build() {
        Ok(steps) => Json(DagResponse {
            ok: true,
            error: None,
            steps,
            run,
        }),
        Err(e) => Json(DagResponse {
            ok: false,
            error: Some(format!("{e:#}")),
            steps: Vec::new(),
            run: None,
        }),
    })
}

/// Surface the DAG config's source steps to the UI as `{id}` entries —
/// the steps with no declared inputs, i.e. what a sync can target.
/// Re-loaded on every call so a config edit in the Setup tab shows up
/// without a backend restart. Returns an empty list (rather than 500)
/// when the file is missing or fails to parse.
async fn sync_sources(State(s): State<AppState>) -> Json<Vec<SourceInfo>> {
    let Ok(checked) = load_dag_config(&s.config_path()) else {
        return Json(Vec::new());
    };
    // Only the steps that survived: a step the loader dropped cannot be
    // synced, and listing it would offer a button that cannot work.
    Json(
        source_ids(&checked)
            .into_iter()
            .map(|id| SourceInfo { id })
            .collect(),
    )
}

/// The query a reading route takes only to refuse it: `refresh`, which
/// is a POST.
#[derive(Debug, Deserialize)]
pub struct RefreshParams {
    #[serde(default)]
    refresh: Option<String>,
}

/// A walk of the data root is a `POST {route}/refresh`, never a GET: a
/// GET is what any link can make the browser send with the person's
/// cookie — an `<img>` in an email, a card's argument, a page on
/// another site. A GET still asking for one is refused by name rather
/// than quietly answered from the last walk.
pub(crate) fn refuse_refresh(route: &str, p: &RefreshParams) -> Result<(), (StatusCode, String)> {
    match p.refresh {
        None => Ok(()),
        Some(_) => Err((
            StatusCode::BAD_REQUEST,
            format!("a GET never walks the data root; POST {route}/refresh does"),
        )),
    }
}

async fn pipeline_storage(
    State(s): State<AppState>,
    Query(p): Query<RefreshParams>,
) -> Result<Json<usage::PipelineStorage>, (StatusCode, String)> {
    refuse_refresh("/api/pipeline/storage", &p)?;
    Ok(storage_snapshot(&s).await)
}

async fn pipeline_storage_refresh(State(s): State<AppState>) -> Json<usage::PipelineStorage> {
    usage::sample_on_demand(&s.usage, &s.app, s.root.clone(), &s.root_tx).await;
    storage_snapshot(&s).await
}

async fn storage_snapshot(s: &AppState) -> Json<usage::PipelineStorage> {
    let steps = usage::declared_trees(&s.config_path());
    Json(s.usage.snapshot(s.root.as_path(), &steps).await)
}

async fn pipeline_disk(State(s): State<AppState>) -> Json<disk_free::DiskFree> {
    let config_path = s.config_path();
    let floor = tokio::task::spawn_blocking(move || disk_free::floor_of(&config_path))
        .await
        .unwrap_or_default();
    Json(s.usage.free.snapshot(floor).await)
}

#[derive(Debug, Serialize)]
struct ModelStarts {
    /// How long the search model took to start the last time, when its
    /// last few starts were all slow; null when they were not.
    always_slow_ms: Option<u64>,
}

async fn pipeline_model_starts(State(s): State<AppState>) -> Result<Json<ModelStarts>, Refusal> {
    use anyhow::Context as _;
    let slow = datalib_runtime::model_starts::always_slow(&s.root)
        .context("read the search model's last starts")
        .map_err(internal)?;
    Ok(Json(ModelStarts {
        always_slow_ms: slow.map(|t| t.as_millis() as u64),
    }))
}

// --- Intent: requests, switches, resets (`dag/README.md` §"What wakes the loop") --

/// A request as the API serves it.
#[derive(Debug, Serialize)]
pub struct RequestView {
    pub id: String,
    /// The steps it syncs, with everything downstream of them.
    pub roots: Vec<String>,
    /// Who opened it: `ui`, `cli`, or the name an agent passed.
    pub by: String,
    /// `open`, or how it ended: `done`, `failed` or `stopped` (`closed` for
    /// an outcome a newer build wrote).
    pub state: &'static str,
    pub stop_requested_by: Option<String>,
    pub failed_step: Option<String>,
}

impl From<RequestRow> for RequestView {
    fn from(r: RequestRow) -> Self {
        RequestView {
            state: match r.closed {
                None => "open",
                Some(Some(outcome)) => outcome.as_str(),
                Some(None) => "closed",
            },
            id: r.id,
            roots: r.roots,
            by: r.opened_by,
            stop_requested_by: r.stop_requested_by,
            failed_step: r.failed_step,
        }
    }
}

/// Who is asking: `{"by": "claude"}`, or no body at all for the UI.
fn by_of(body: &[u8]) -> Result<String, Refusal> {
    #[derive(Deserialize)]
    struct By {
        by: Option<String>,
    }
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok("ui".to_string());
    }
    let by: By = serde_json::from_slice(body)
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("not a JSON body: {e}")))?;
    Ok(by.by.unwrap_or_else(|| "ui".to_string()))
}

#[derive(Debug, Deserialize)]
struct OpenRequest {
    /// Step ids; empty syncs every source.
    #[serde(default)]
    roots: Vec<String>,
    #[serde(default)]
    by: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ResetRequest {
    /// Step ids.
    targets: Vec<String>,
    #[serde(default)]
    by: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CompactRequest {
    /// Step ids; none for every step that takes the verb.
    #[serde(default)]
    targets: Vec<String>,
    /// Also fold each render store's history into one commit.
    #[serde(default)]
    drop_old_versions_on_derived_data: bool,
    #[serde(default)]
    by: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PurgeRequest {
    /// Group ids the config no longer names.
    groups: Vec<String>,
    #[serde(default)]
    by: Option<String>,
}

type Refusal = (StatusCode, String);

/// A read of the run store that failed, as the route's answer: a store
/// in another shape names what brings it up to date.
fn unread(e: anyhow::Error) -> Refusal {
    tracing::error!("read the run store: {e:#}");
    (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
}

/// The same, where a query the log's vocabulary cannot read is the
/// caller's to fix.
fn unread_query(e: anyhow::Error) -> Refusal {
    match e.downcast_ref::<datalib_runs::QueryError>() {
        Some(q) => (StatusCode::BAD_REQUEST, q.to_string()),
        None => unread(e),
    }
}

fn internal(e: anyhow::Error) -> Refusal {
    tracing::error!("intent: {e:#}");
    (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
}

async fn supervisor_store(
    s: &AppState,
) -> Result<&datalib_supervisor_store::store::Store, Refusal> {
    s.sync.supervisor_store().await.map_err(internal)
}

/// `GET /api/requests` — the open requests, then the newest closed ones.
async fn requests_list(State(s): State<AppState>) -> Result<Json<Vec<RequestView>>, Refusal> {
    let rows = supervisor_store(&s)
        .await?
        .recent_requests(100)
        .await
        .map_err(internal)?;
    Ok(Json(rows.into_iter().map(RequestView::from).collect()))
}

/// `POST /api/requests` — sync `roots` and everything downstream of them,
/// as one request per group the roots belong to, so each source's sync
/// can be stopped without stopping the others'. Refused, with the reason,
/// when the config cannot run or lacks a root.
async fn request_open(
    State(s): State<AppState>,
    Json(req): Json<OpenRequest>,
) -> Result<Json<Vec<RequestView>>, Refusal> {
    let checked = datalib_step_graph::config_check::load_config(&s.root)
        .map_err(|e| (StatusCode::CONFLICT, e))?;
    let roots = if req.roots.is_empty() {
        source_ids(&checked)
    } else {
        req.roots
    };
    if let Some(unknown) = roots.iter().find(|r| !checked.graph.by_id.contains_key(*r)) {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("the config has no step {unknown:?}"),
        ));
    }
    let store = supervisor_store(&s).await?;
    let by = req.by.unwrap_or_else(|| "ui".to_string());
    let open = store.open_requests().await.map_err(internal)?;
    let mut listener =
        datalib_supervisor_store::announce::Listener::new(store, "POST /api/requests");
    let mut answer = Vec::new();
    let mut opened = Vec::new();
    for roots in by_group(&checked.graph, roots) {
        // A sync of these steps that is already open is this sync: a
        // second click is not a second run. (A second request from
        // anywhere else still is: the loop runs its steps once more when
        // the first ends.)
        let wanted: BTreeSet<&str> = roots.iter().map(String::as_str).collect();
        let same = open.iter().find(|r| {
            r.stop_requested_by.is_none()
                && r.roots.iter().map(String::as_str).collect::<BTreeSet<_>>() == wanted
        });
        if let Some(same) = same {
            answer.push(RequestView::from(same.clone()));
            continue;
        }
        let id = store.open_request(&roots, &by).await.map_err(internal)?;
        opened.push(id.clone());
        answer.push(RequestView {
            id,
            roots,
            by: by.clone(),
            state: "open",
            stop_requested_by: None,
            failed_step: None,
        });
    }
    // Answered once the loop has started serving them (a step's row names
    // the request, or it has closed), so rows read after this show their
    // steps as wanted. A loop whose config lacks a root leaves
    // it for the next sync, so the wait is bounded.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    for id in &opened {
        while !store.serving_started(id).await.map_err(internal)? {
            if tokio::time::timeout_at(deadline, listener.next())
                .await
                .is_err()
            {
                break;
            }
        }
    }
    Ok(Json(answer))
}

/// `roots` split by the group each step belongs to, groups in the order
/// they first appear.
fn by_group(graph: &datalib_step_graph::Graph, roots: Vec<String>) -> Vec<Vec<String>> {
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for root in roots {
        let group = graph
            .by_id
            .get(&root)
            .and_then(|&i| graph.steps[i].group.clone())
            .unwrap_or_else(|| root.clone());
        match groups.iter_mut().find(|(g, _)| *g == group) {
            Some((_, of)) => of.push(root),
            None => groups.push((group, vec![root])),
        }
    }
    groups.into_iter().map(|(_, of)| of).collect()
}

/// `POST /api/requests/{id}/stop` — asking, not doing: the loop stops the
/// steps only this request wants, and closes it.
async fn request_stop(
    State(s): State<AppState>,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Result<StatusCode, Refusal> {
    let store = supervisor_store(&s).await?;
    if store.request(&id).await.map_err(internal)?.is_none() {
        return Err((StatusCode::NOT_FOUND, format!("no request {id}")));
    }
    let by = by_of(&body)?;
    store.request_stop(&id, &by).await.map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/steps/{id}/turn_off` — every sync skips the step until it
/// is turned on, and one running is stopped; what reads it waits.
async fn step_turn_off(
    State(s): State<AppState>,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Result<StatusCode, Refusal> {
    let checked = datalib_step_graph::config_check::load_config(&s.root)
        .map_err(|e| (StatusCode::CONFLICT, e))?;
    if !checked.graph.by_id.contains_key(&id) {
        return Err((
            StatusCode::NOT_FOUND,
            format!("the config has no step {id:?}"),
        ));
    }
    let by = by_of(&body)?;
    supervisor_store(&s)
        .await?
        .turn_off(&id, &by)
        .await
        .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/steps/{id}/turn_on` — syncs include it again; this alone
/// starts nothing.
async fn step_turn_on(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, Refusal> {
    supervisor_store(&s)
        .await?
        .turn_on(&id)
        .await
        .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/reset` — empty what the targets wrote and sync what reads
/// them, so the emptiness reaches the grid. 204 once the targets are
/// empty; 202 when they have not stopped yet, and the loop empties them
/// once they have; 409, with the reason, for one it cannot reset.
async fn reset_steps(
    State(s): State<AppState>,
    Json(req): Json<ResetRequest>,
) -> Result<StatusCode, Refusal> {
    if req.targets.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "nothing to reset".into()));
    }
    let by = req.by.unwrap_or_else(|| "ui".to_string());
    wiped(s.sync.reset(&req.targets, &by).await)
}

/// `POST /api/purge` — delete the trees of groups gone from the config.
/// 204 once they are gone; 202 when their steps have not stopped yet, and
/// the loop deletes them once they have; 409, with the reason, for a
/// group still configured.
async fn purge_groups(
    State(s): State<AppState>,
    Json(req): Json<PurgeRequest>,
) -> Result<StatusCode, Refusal> {
    let by = req.by.unwrap_or_else(|| "ui".to_string());
    wiped(s.sync.purge(&req.groups, &by).await)
}

/// `POST /api/compact` — give back the disk no commit reaches and write
/// each store back in order, keeping every commit; with `drop_old_versions_on_derived_data`, also fold each render
/// store's history into one commit (`step_protocol.md` § Compact and
/// collect). No targets is every step that takes the verb. 204 once done;
/// 202 when it is not over within ten seconds, because its steps or what
/// reads them have not stopped yet or it is still running; 409, with the
/// reason, when a target is a step the config lacks or whose program does
/// not take the verb, or when a step's run with the verb failed within
/// those ten seconds.
async fn compact(
    State(s): State<AppState>,
    Json(req): Json<CompactRequest>,
) -> Result<StatusCode, Refusal> {
    let by = req.by.unwrap_or_else(|| "ui".to_string());
    wiped(
        s.sync
            .compact(&req.targets, req.drop_old_versions_on_derived_data, &by)
            .await,
    )
}

fn wiped(answer: Result<supervisor::WipeAnswer, String>) -> Result<StatusCode, Refusal> {
    match answer {
        Ok(supervisor::WipeAnswer::Done) => Ok(StatusCode::NO_CONTENT),
        Ok(supervisor::WipeAnswer::Queued) => Ok(StatusCode::ACCEPTED),
        Err(why) => Err((StatusCode::CONFLICT, why)),
    }
}

async fn sync_stream(
    State(s): State<AppState>,
) -> Sse<impl futures::Stream<Item = Result<Event, std::convert::Infallible>>> {
    use tokio::sync::broadcast::error::RecvError;

    // A slow client that lags drops the gap rather than the connection.
    let stream = futures::stream::unfold(s.root_tx.subscribe(), |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(frame) => {
                    let data = serde_json::to_string(&frame).unwrap_or_default();
                    return Some((Ok(Event::default().event("root").data(data)), rx));
                }
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return None,
            }
        }
    });
    let stream = futures::StreamExt::take_until(stream, s.shutting_down.fired());
    Sse::new(stream).keep_alive(KeepAlive::default())
}

#[derive(Debug, Deserialize)]
struct RunsParams {
    /// Only runs an invocation of this step served.
    #[serde(default)]
    step: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
}

/// `GET /api/runs` — the newest runs, newest first: each request and job
/// from `system/supervisor.sqlite`, and each run an older build recorded
/// in the run store (`runs_view.rs`).
async fn runs_list(
    State(s): State<AppState>,
    Query(p): Query<RunsParams>,
) -> Result<Json<Vec<runs_view::RunView>>, Refusal> {
    let limit = p.limit.unwrap_or(50).clamp(1, 1000);
    let store = supervisor_store(&s).await?;
    let steps = p.step.map(|s| vec![s]);
    runs_view::list(&s.root, store, steps.as_deref(), limit)
        .await
        .map(Json)
        .map_err(unread)
}

/// `GET /api/runs/{run}/invocations` — the invocations started for one
/// request or job, oldest first, each with how it went. Empty for a run
/// an older build recorded, which had none.
async fn run_invocations(
    State(s): State<AppState>,
    Path(run): Path<String>,
) -> Result<Json<Vec<datalib_runs::InvocationRow>>, Refusal> {
    datalib_runs::invocations_of(&s.root, &run)
        .await
        .map(Json)
        .map_err(unread)
}

/// One log line in full, for the inspector: the line, and the process
/// that wrote it.
#[derive(Debug, Serialize)]
pub struct LogLineResponse {
    pub line: datalib_runs::LogLine,
    pub process: Option<datalib_runs::ProcessRow>,
}

/// `GET /api/log/{seq}` — one line by its store sequence number; 404
/// when the store no longer has it.
async fn log_line(
    State(s): State<AppState>,
    Path(seq): Path<i64>,
) -> Result<Json<LogLineResponse>, Refusal> {
    let line = datalib_runs::log_line(&s.root, seq)
        .await
        .map_err(unread)?
        .ok_or((StatusCode::NOT_FOUND, format!("no log line {seq}")))?;
    let process = datalib_runs::process(&s.root, &line.process_id)
        .await
        .map_err(unread)?;
    Ok(Json(LogLineResponse { line, process }))
}

#[derive(Debug, Deserialize)]
struct ProcessesParams {
    /// Only the processes of this run: the attempts of a request's or a
    /// job's invocations, or an older build's run's runner and steps.
    #[serde(default)]
    run: Option<String>,
    /// Only processes of this kind (`http` for the server's launches).
    #[serde(default)]
    process: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
}

/// `GET /api/processes` — every process the store holds, newest first:
/// the server's launches, the runners, each attempt of each invocation
/// with how it ended. The log panel's unit: a line belongs to one of
/// these.
async fn processes_list(
    State(s): State<AppState>,
    Query(p): Query<ProcessesParams>,
) -> Result<Json<Vec<datalib_runs::ProcessRow>>, Refusal> {
    let limit = p.limit.unwrap_or(200).clamp(1, 5000);
    datalib_runs::processes(&s.root, p.run.as_deref(), p.process.as_deref(), limit)
        .await
        .map(Json)
        .map_err(unread)
}

/// One step in one run: its newest invocation for it (an older build's
/// run: its row), and what it reported.
#[derive(Debug, Serialize)]
pub struct RunStepInfo {
    #[serde(flatten)]
    pub row: datalib_runs::SnapshotStep,
    pub progress: DagStepProgress,
}

#[derive(Debug, Serialize)]
pub struct RunStepsResponse {
    pub run: Option<runs_view::RunView>,
    pub steps: Vec<RunStepInfo>,
}

/// `GET /api/runs/{run}/steps` — every step's state and numbers for one
/// run, past or in flight. `run: null` for a run nothing has.
async fn run_steps(
    State(s): State<AppState>,
    Path(run): Path<String>,
) -> Result<Json<RunStepsResponse>, Refusal> {
    let store = supervisor_store(&s).await?;
    let Some(view) = runs_view::one(&s.root, store, &run).await.map_err(unread)? else {
        return Ok(Json(RunStepsResponse {
            run: None,
            steps: Vec::new(),
        }));
    };
    let snap = datalib_runs::snapshot_of(&s.root, Some(&run))
        .await
        .map_err(unread)?;
    let mut progress = progress_by_step(&snap, &now_utc());
    let steps = snap
        .steps
        .iter()
        .map(|st| RunStepInfo {
            row: st.clone(),
            progress: progress.remove(&st.step).unwrap_or(DagStepProgress {
                msg: None,
                metrics: Default::default(),
                errors: 0,
                progress_age_secs: None,
                log_age_secs: None,
                queue_drain: None,
                updated_at_utc: st.updated_at_utc.clone(),
            }),
        })
        .collect();
    Ok(Json(RunStepsResponse {
        run: Some(view),
        steps,
    }))
}

#[derive(Debug, Deserialize)]
struct RunLogParams {
    /// Only this step's lines; omit for every step of the run.
    #[serde(default)]
    step: Option<String>,
    /// Only lines after this `seq` — how a client tails: remember the
    /// last `seq` it saw and ask again on the next `log` frame.
    #[serde(default)]
    after_seq: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
}

/// `GET /api/runs/{run}/log` — the lines of a request's or a job's
/// invocations, or of an older build's run, oldest first, as
/// `app_schema::runs::LogRow`.
async fn run_log(
    State(s): State<AppState>,
    Path(run): Path<String>,
    Query(p): Query<RunLogParams>,
) -> Result<Json<Vec<datalib_runs::LogLine>>, Refusal> {
    let limit = p.limit.unwrap_or(2000).clamp(1, 20_000);
    datalib_runs::log_after(
        &s.root,
        &run,
        p.step.as_deref(),
        p.after_seq.unwrap_or(0),
        limit,
    )
    .await
    .map(Json)
    .map_err(unread)
}

/// A parameter this does not take is refused, not ignored: the run, the
/// process, the step and the attempt are search terms (`run:`,
/// `process_id:`, `step:`, `attempt:`), and a caller still sending them
/// as parameters would otherwise get every line back.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LogParams {
    /// The search bar, in the grammar every grid shares (`datalib_query`):
    /// `level:warn -target:sqlx "history"`, and what the panel's pickers
    /// write there: `run:`, `process_id:`, `step:`, `attempt:`.
    #[serde(default)]
    q: String,
    /// The lines after this `seq`: how a panel follows the tail.
    #[serde(default)]
    after_seq: Option<i64>,
    /// The newest lines before this `seq`: how a panel pages back.
    #[serde(default)]
    before_seq: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
}

/// `GET /api/log?q=…` — log lines across every run the
/// store holds unless `run` narrows it: the newest `limit` of them, or the
/// page `after_seq` or `before_seq` names, oldest first either way. A `q`
/// naming a key a log line does not have is a 400 with the key spelled
/// out, and so are both cursors at once.
async fn log_lines(
    State(s): State<AppState>,
    Query(p): Query<LogParams>,
) -> Result<Json<Vec<datalib_runs::LogLine>>, (StatusCode, String)> {
    let limit = p.limit.unwrap_or(5000).clamp(1, 50_000);
    let cursor = match (p.after_seq, p.before_seq) {
        (None, None) => datalib_runs::LogCursor::Newest,
        (Some(seq), None) => datalib_runs::LogCursor::After(seq),
        (None, Some(seq)) => datalib_runs::LogCursor::Before(seq),
        (Some(_), Some(_)) => {
            return Err((
                StatusCode::BAD_REQUEST,
                "ask for the lines after_seq or before_seq a line, not both".to_string(),
            ));
        }
    };
    let q = datalib_runs::LogQuery {
        q: &p.q,
        cursor,
        limit,
    };
    datalib_runs::log_query(&s.root, &q)
        .await
        .map(Json)
        .map_err(unread_query)
}

/// The keys the run log's search bar offers as a person types.
async fn log_keys() -> Json<Vec<datalib_columns::SearchKeySpec>> {
    Json(log_key_specs())
}

#[derive(Debug, Deserialize)]
struct LogValuesParams {
    key: String,
    #[serde(default)]
    typed: String,
    #[serde(default)]
    q: String,
}

/// `GET /api/log/values?key=…&typed=…&q=…`: what the run log's search
/// bar suggests for one key's value.
async fn log_values(
    State(s): State<AppState>,
    Query(p): Query<LogValuesParams>,
) -> Result<Json<Vec<datalib_columns::ValueSuggestion>>, (StatusCode, String)> {
    let values = datalib_runs::log_values(&s.root, &p.q, &p.key, &p.typed)
        .await
        .map_err(unread_query)?;
    Ok(Json(
        values
            .into_iter()
            .map(|(value, count)| datalib_columns::ValueSuggestion {
                value,
                count,
                label: None,
            })
            .collect(),
    ))
}

fn log_key_specs() -> Vec<datalib_columns::SearchKeySpec> {
    use datalib_columns::{KeyValues, SearchKeySpec};
    use strum::VariantArray;
    let words = |all: Vec<&'static str>| KeyValues::Words { words: all };
    datalib_runs::key_names()
        .into_iter()
        .map(|key| SearchKeySpec {
            key,
            aliases: &[],
            values: match key {
                "group" => KeyValues::Group,
                "step" => KeyValues::Step,
                "level" | "min_level" => words(
                    datalib_runs::LogLevel::VARIANTS
                        .iter()
                        .map(|l| l.as_str())
                        .collect(),
                ),
                "stream" => words(
                    datalib_runs::Stream::VARIANTS
                        .iter()
                        .map(|s| s.as_str())
                        .collect(),
                ),
                _ => KeyValues::Text,
            },
            partial: false,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The log's bar draws a group or a step as its chip and offers the
    /// level words; every key it offers is one the log query reads.
    #[test]
    fn the_log_offers_every_key_it_reads() {
        use datalib_columns::KeyValues;
        let keys = log_key_specs();
        let values = |key: &str| keys.iter().find(|k| k.key == key).map(|k| k.values.clone());
        assert_eq!(values("group"), Some(KeyValues::Group));
        assert_eq!(values("step"), Some(KeyValues::Step));
        assert_eq!(values("msg"), Some(KeyValues::Text));
        assert!(
            matches!(values("min_level"), Some(KeyValues::Words { words }) if words.contains(&"warn"))
        );
        let names: Vec<&str> = keys.iter().map(|k| k.key).collect();
        assert_eq!(names, datalib_runs::key_names());
    }

    fn proxied(content_type: &str) -> Response<Body> {
        proxied_response(applets::ProxyResponse {
            status: 200,
            content_type: content_type.into(),
            rows_read: None,
            sql_work: None,
            body: b"<script>1</script>".to_vec(),
        })
    }

    fn header_of(r: &Response<Body>, name: header::HeaderName) -> Option<&str> {
        r.headers().get(name).and_then(|v| v.to_str().ok())
    }

    /// The applet's status and a type a browser only shows pass through;
    /// the header, not the body, is what a browser reads.
    #[test]
    fn proxied_answers_keep_their_status_and_a_shown_type() {
        let json = proxied("application/json");
        assert_eq!(json.status(), StatusCode::OK);
        assert_eq!(
            header_of(&json, header::CONTENT_TYPE),
            Some("application/json")
        );
        assert_eq!(
            header_of(&json, header::X_CONTENT_TYPE_OPTIONS),
            Some("nosniff")
        );
    }

    /// Whatever type an applet names, its answer runs nothing in the
    /// app's origin: `text/xsl` and a comma list are rendered as pages by
    /// browsers, and no list of such types is ever complete.
    #[test]
    fn proxied_answers_run_nothing_whatever_their_type() {
        for ct in [
            "text/xsl; charset=utf-8",
            "text/plain,text/html",
            "text/html, application/x-foo",
            "application/x-never-heard-of-it",
            "application/json",
            "image/png",
            "",
        ] {
            assert_eq!(
                header_of(&proxied(ct), header::CONTENT_SECURITY_POLICY),
                Some(embed::DATA_DOCUMENT_CSP),
                "{ct:?}"
            );
        }
    }

    /// A `.js` a sender attached is served as bytes: under `nosniff` a
    /// `<script src>` refuses it, so the app page's `script-src 'self'`
    /// cannot be turned into a way to run it.
    #[test]
    fn proxied_scripts_are_not_runnable() {
        for ct in [
            "text/javascript",
            "application/javascript",
            "application/wasm",
            "text/css",
        ] {
            let r = proxied(ct);
            assert_eq!(
                header_of(&r, header::CONTENT_TYPE),
                Some("application/octet-stream"),
                "{ct}"
            );
        }
    }

    /// The ages are how long a running step has gone without a metric
    /// moving and without logging — the two together being #136's "busy but not
    /// advancing" (long progress age, short log age) as distinct from
    /// "silent" (both long). A finished step has no ages.
    #[test]
    fn ages_are_derived_from_the_snapshot() {
        use datalib_runs::{MetricValue, SnapshotStep};
        let snap = datalib_runs::Snapshot {
            steps: vec![
                SnapshotStep {
                    step: "a/ingest".into(),
                    state: "running".into(),
                    started_at_utc: Some("2026-09-14T10:00:00.000000+00:00".into()),
                    ..Default::default()
                },
                SnapshotStep {
                    step: "b/ingest".into(),
                    state: "succeeded".into(),
                    ..Default::default()
                },
            ],
            metrics: vec![MetricValue {
                step: "a/ingest".into(),
                name: "rows_upserted_total".into(),
                labels: "table=t".into(),
                value: 700,
                updated_at_utc: "2026-09-14T10:01:00.000000+00:00".into(),
                ..Default::default()
            }],
            last_log_at: [(
                "a/ingest".to_string(),
                "2026-09-14T10:02:50.000000+00:00".to_string(),
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let by = progress_by_step(&snap, "2026-09-14T10:03:00.000000+00:00");
        let a = &by["a/ingest"];
        assert_eq!(a.metrics["rows_upserted_total{table=t}"], 700);
        assert_eq!(
            a.progress_age_secs,
            Some(120),
            "two minutes since the metric moved"
        );
        assert_eq!(a.log_age_secs, Some(10), "but it logged ten seconds ago");
        let b = &by["b/ingest"];
        assert_eq!(
            (b.progress_age_secs, b.log_age_secs),
            (None, None),
            "not running"
        );
    }

    /// The queue's series go through the real writer, the real store and
    /// the snapshot's query into the drain the ETA reads. The counter's
    /// value when the window opened is what makes the pace right: if the
    /// query ever stopped returning `dequeued_total` samples — a name
    /// spelled two ways — the drain would read the run's whole 140 as
    /// taken off in two minutes, and this fails.
    #[tokio::test]
    async fn the_eta_reads_the_queue_series_the_runner_writes() {
        use datalib_metrics::{DEQUEUED, QUEUED};
        let root = tempfile::tempdir().unwrap();
        let now = datalib_time::IsoOffsetTimestamp::now_local();
        let ago = |secs: i64| now.bump_micros(-secs * 1_000_000).to_utc_and_offset().0;
        {
            let w = datalib_runs::LoopWriter::start(
                root.path(),
                None,
                datalib_runs::Retention::default(),
            )
            .unwrap();
            w.invocation(datalib_runs::InvocationRow {
                invocation_id: "i".into(),
                step: "s".into(),
                state: "running".into(),
                attempt: 1,
                started_at_utc: ago(300),
                updated_at_utc: ago(300),
                ..Default::default()
            });
            let metric = |name: &str, value: i64, at: String| datalib_runs::InvocationMetricRow {
                invocation_id: "i".into(),
                step: "s".into(),
                name: name.into(),
                labels: "from=p".into(),
                value,
                updated_at_utc: at,
                ..Default::default()
            };
            w.metric(metric(QUEUED, 10, ago(200)));
            w.metric(metric(DEQUEUED, 100, ago(200)));
            // Sampled on its own flush, so the later values are samples
            // of their own rather than coalescing with these.
            w.flush().await;
            w.metric(metric(QUEUED, 60, ago(30)));
            w.metric(metric(DEQUEUED, 140, ago(30)));
        }
        let snap = datalib_runs::snapshot(root.path()).await.unwrap();
        let by = progress_by_step(&snap, &now_utc());
        let drain = by["s"]
            .queue_drain
            .expect("a queue with samples has a drain");
        assert!(drain.counted, "{drain:?}");
        assert_eq!((drain.taken, drain.queued_then), (40, 10), "{drain:?}");
        assert!((119.0..130.0).contains(&drain.secs), "{drain:?}");
    }

    fn source_ids_of(text: &str) -> Vec<String> {
        let checked = datalib_step_graph::config_check::check_text(text);
        assert!(
            checked.is_clean(),
            "expected a clean config, got {:?}",
            checked.diagnostics
        );
        source_ids(&checked)
    }

    /// Whatever the scaffold emits has to survive the round trip the
    /// user is about to put it through: parse as TOML, then pass the
    /// runner's own validation, with nothing at all to report.
    #[test]
    fn scaffold_is_valid_toml() {
        let text = STARTER_CONFIG;
        let checked = datalib_step_graph::config_check::check_text(text);
        assert!(
            checked.is_clean(),
            "scaffold rejected: {}\n---\n{text}",
            checked.render(std::path::Path::new("scaffold"))
        );
        // The `unified_grid_and_search_index` step has no source to read yet, so on a scaffolded
        // root it is the one step with no declared inputs. It is what
        // a sync can name until the first source is added — and
        // running it against nothing is a no-op, not an error.
        assert_eq!(
            source_ids(&checked),
            ["unified_grid_and_search_index/unified_grid_and_search_index"]
        );
        // And it declares the applet that serves the Library tree,
        // search and documents (`has_index`), and the contacts and Annotations apps, which a new root gets on by
        // default.
        let applets: Vec<&str> = checked.cfg.applets.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(
            applets,
            [
                UNIFIED_GRID_AND_SEARCH_INDEX_APPLET,
                CONTACTS_APPLET,
                ANNOTATIONS_APPLET
            ]
        );
    }

    /// A scaffolded root has no *sources*, even though its index step has
    /// no declared inputs. Counting those would tell someone
    /// with an empty library that they already have a data source —
    /// the confusion `POST /api/config/init` exists to end.
    #[test]
    fn a_scaffolded_root_reports_no_sources() {
        let ids = source_ids_of(STARTER_CONFIG);
        assert_eq!(
            ids,
            ["unified_grid_and_search_index/unified_grid_and_search_index"]
        );
        assert_eq!(configured_source_count(&ids), 0);
    }

    /// ...and a real source counts, while the index steps beside it
    /// still don't.
    #[test]
    fn a_source_counts_but_the_index_steps_never_do() {
        let text = format!(
            "{}\n[[steps]]\nid = \"slack/raw\"\ncommand = \"c\"\n",
            STARTER_CONFIG
        );
        assert_eq!(configured_source_count(&source_ids_of(&text)), 1);
    }

    /// TOML is the only format the server accepts; a legacy config
    /// PUT here is a parse error, not a silent reinterpretation.
    #[test]
    fn only_toml_is_accepted() {
        assert_eq!(
            source_ids_of("[[steps]]\nid = \"x/raw\"\ncommand = \"s\"\n"),
            ["x/raw"]
        );
        for legacy in [
            "steps:\n  - id: x\n    command: s\n",
            "sources:\n  - name: x\n",
        ] {
            let v = config_verdict(legacy);
            assert!(!v.ok, "{legacy:?} should be rejected");
            assert_eq!(
                v.diagnostics[0].severity,
                datalib_config::Severity::Fatal,
                "YAML is not a config at all, not a config with a bad entry"
            );
        }
    }

    /// The PUT door stays stricter than the loader: a config with one
    /// rejected entry *loads* — that is the whole of #209 — and is
    /// still refused a write, because the caller is holding the text
    /// and can fix it now. `docs/agent_user.md` promises that only a
    /// clean config ever lands.
    #[test]
    fn put_refuses_what_the_loader_would_tolerate() {
        let text = format!(
            "{}\n[[steps]]\nid = \"slack/raw\"\ncommand = \"c\"\ntitle = \"Work\"\n",
            STARTER_CONFIG
        );
        // The loader keeps everything but the bad step…
        let checked = datalib_step_graph::config_check::check_text(&text);
        assert!(!checked.is_fatal());
        assert_eq!(checked.dropped(), 1);
        assert!(checked
            .cfg
            .applets
            .iter()
            .any(|a| a.id == UNIFIED_GRID_AND_SEARCH_INDEX_APPLET));

        // …and the PUT refuses it anyway, naming every problem so the
        // caller needs one round-trip rather than one per mistake.
        let v = config_verdict(&text);
        assert!(!v.ok);
        assert_eq!(v.diagnostics.len(), 1);
        assert!(v.error.unwrap().contains("title"));
    }
}
