//! `datalib-applet datalib_annotations` — the Annotations app: the one
//! writer of `datalib_curated/datalib_annotations/`. It serves the labels a
//! person makes and nests, what is said about a thing (its filings, stars,
//! pick and comments) and what is filed under a label, takes a person's
//! word on each, and takes agents' suggestions for a person to review.
//! `GET /` lists every route. It reads the contacts store, read-only, to
//! follow a merge: what was said of a merged-away contact is the
//! survivor's.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    middleware,
    response::{IntoResponse, Json, Response},
    Router,
};
use datalib_annotations::{Annotation, LabelRef, Proposals, Refused, Store};
use serde::Deserialize;
use serde_json::json;

use crate::route_list::{About, Api, RouteKind, Verb};

const DATA_ROOT_ENV: &str = datalib_step_protocol::env::DATALIB_DAG_DATA_ROOT;
const RECENT_LIMIT: u32 = 50;

const ABOUT: About = About {
    about: "The Annotations app: what a person says about anything with a name: a contact, a \
            handle, a document, a place, an annotation. Labels a person makes and nests, a \
            thing filed under any number of them, one to five stars, a thumbs up or down, and \
            comments, a reply being a comment on a comment. A source's own labels and stars \
            stay the source's; search finds both under one key.",
    mount: "/applet/datalib_annotations/",
    for_agents: "Send what you would say to `POST /proposals`: it waits for the person. Read \
                 `GET /suggestions` and `POST /about` first.",
    guide: "datalib-step help annotations-app",
};

struct App {
    store: Store,
    root: PathBuf,
}

type AppState = State<Arc<App>>;

pub fn serve(socket: PathBuf, read_only: bool) -> Result<()> {
    let root = std::env::var_os(DATA_ROOT_ENV)
        .map(PathBuf::from)
        .with_context(|| {
            format!(
                "{DATA_ROOT_ENV} is not set. The gateway sets it to the data root; \
                 to run this by hand, set it yourself"
            )
        })?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("build tokio runtime")?;
    rt.block_on(async move {
        let store = Store::open(&root).await.with_context(|| {
            format!("open {}", datalib_annotations::store_path(&root).display())
        })?;
        let app = Arc::new(App { store, root });
        let listener = datalib_applet_socket::listen(&socket)
            .with_context(|| format!("listen on {}", socket.display()))?;
        let gate = Arc::new(crate::gate::Gate::from_env(read_only, api().reads())?);
        let router = routes(app).layer(middleware::from_fn_with_state(
            gate.clone(),
            crate::gate::require_gateway,
        ));
        tracing::info!(socket = %socket.display(), "listening");
        crate::print_ready(&gate);
        axum::serve(listener, router).await.context("serve")
    })
}

fn routes(app: Arc<App>) -> Router {
    api().into_router().with_state(app)
}

/// What `datalib-applet datalib_annotations --help` prints after its flags.
pub fn routes_help() -> String {
    api().help_text()
}

fn api() -> Api<Arc<App>> {
    use RouteKind::{Person, Propose, Read};
    use Verb::{Delete, Get, Post, Put};
    Api::new(ABOUT)
        .add(
            Get,
            "/labels",
            Read,
            "`{labels: [{label_uuid, node, name, parent_uuid, role, path, filed, has_labels}]}`: \
             every label, by path; `filed` counts what is filed directly under it",
            labels,
        )
        .add(
            Post,
            "/labels",
            Person,
            "`{name, parent_uuid?}`: make a label, at the top or inside another. Answers \
             `{label_uuid}`",
            make_label,
        )
        .add(
            Get,
            "/label/{label_uuid}",
            Read,
            "`{label, filed}`: a label and what is filed directly under it, in",
            label,
        )
        .add(
            Post,
            "/label/{label_uuid}/rename",
            Person,
            "`{name}`: rename a label; every link, filing and search naming it follows",
            rename_label,
        )
        .add(
            Post,
            "/label/{label_uuid}/move",
            Person,
            "`{parent_uuid}`: move a label inside another, or to the top (`null`)",
            move_label,
        )
        .add(
            Delete,
            "/label/{label_uuid}",
            Person,
            "remove a label with no labels inside it, and every filing under it",
            remove_label,
        )
        .add(
            Post,
            "/about",
            Read,
            "`{targets}`: `{about: {<target>: [annotation]}}`, everything said about each, an \
             agent's suggestions included (`awaiting`). A merged-away contact answers as its \
             survivor",
            about,
        )
        .add(
            Post,
            "/file",
            Person,
            "`{targets, label_uuid | role | label, in, shown_as?}`: file each target under the \
             label (`in: true`), say it is not (`false`), or neither again (`null`). `label`, a \
             name, finds the label called that or makes it at the top; `shown_as` is what the \
             targets are called, one name or a list of one each, drawn for a target once it is \
             gone. Answers `{changed}`",
            file,
        )
        .add(
            Post,
            "/rate",
            Person,
            "`{targets, stars, shown_as?}`: one to five stars, or `null` to take them off",
            rate,
        )
        .add(
            Post,
            "/pick",
            Person,
            "`{targets, pick, shown_as?}`: thumbs up (`1`) or down (`-1`), or `null` to take it \
             off",
            pick,
        )
        .add(
            Post,
            "/comments",
            Person,
            "`{target, text, shown_as?}`: a comment; on an annotation's name \
             (`datalib:annotation/<uuid>`), a reply. Answers `{annotation_uuid}`",
            comment,
        )
        .add(
            Put,
            "/annotation/{annotation_uuid}",
            Person,
            "`{text}`: change a comment's words",
            edit_comment,
        )
        .add(
            Delete,
            "/annotation/{annotation_uuid}",
            Person,
            "remove one annotation, whoever made it",
            remove,
        )
        .add(
            Get,
            "/recent",
            Read,
            "`?limit=`: `{annotations}`, the newest a person made or said Yes to",
            recent,
        )
        .add(
            Post,
            "/proposals",
            Propose,
            "an agent's batch, one commit: `{agent, run?, annotations: [{target, shown_as?, kind, \
             label_uuid | role | label, value?, text?, reason?, confidence?}]}`; `kind` is \
             `filing` (value 1 in, 0 out; 1 if absent), `rating` (1 to 5), `pick` (1 or -1) or \
             `comment` (`text`). Answers `{written, already, skipped: [{what, why}]}`",
            propose,
        )
        .add(
            Get,
            "/suggestions",
            Read,
            "`{suggestions}`: every agent's annotation waiting for the person, least sure \
             first. None of it is filed, rated or found by a search until Yes",
            suggestions,
        )
        .add(
            Post,
            "/review/confirm",
            Person,
            "`{annotations}`, uuids: say Yes to each of an agent's annotations",
            confirm,
        )
        .add(
            Post,
            "/review/reject",
            Person,
            "`{annotations}`: say No to each: a filing flips, a rating or pick is kept with no \
             value so it is not suggested again, a comment goes",
            reject,
        )
        .add(Get, "/health", Read, "`{ok: true}`", || async {
            Json(json!({"ok": true}))
        })
}

struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

/// Anything the store could not do is ours; what it refused, saying why,
/// is the asker's to fix.
fn failed(e: anyhow::Error) -> ApiError {
    let msg = format!("{e:#}");
    tracing::error!(error = %msg, "annotations store");
    ApiError(StatusCode::INTERNAL_SERVER_ERROR, msg)
}

fn refused(r: Refused) -> ApiError {
    ApiError(StatusCode::CONFLICT, r.0)
}

/// What a store call answers: done, refused (409), or failed (500).
fn answer<T>(got: Result<Result<T, Refused>>) -> Result<T, ApiError> {
    got.map_err(failed)?.map_err(refused)
}

async fn labels(State(app): AppState) -> Result<Json<serde_json::Value>, ApiError> {
    let labels = app.store.labels().await.map_err(failed)?;
    Ok(Json(json!({ "labels": labels })))
}

#[derive(Deserialize)]
struct MakeLabel {
    name: String,
    #[serde(default)]
    parent_uuid: Option<String>,
}

async fn make_label(
    State(app): AppState,
    Json(body): Json<MakeLabel>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let uuid = answer(
        app.store
            .make_label(&body.name, body.parent_uuid.as_deref())
            .await,
    )?;
    Ok(Json(json!({ "label_uuid": uuid })))
}

async fn label(
    State(app): AppState,
    Path(uuid): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Some(label) = app.store.label(&uuid).await.map_err(failed)? else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            format!("the Annotations app has no label {uuid}"),
        ));
    };
    let filed = app.store.filed_under(&uuid).await.map_err(failed)?;
    let survivors = survivors(&app, filed.iter().map(|a| a.target.as_str())).await?;
    let mut seen = BTreeSet::new();
    let filed: Vec<Annotation> = filed
        .into_iter()
        .map(|mut a| {
            if let Some(s) = survivors.get(&a.target) {
                a.target = s.clone();
            }
            a
        })
        .filter(|a| seen.insert(a.target.clone()))
        .collect();
    Ok(Json(json!({ "label": label, "filed": filed })))
}

#[derive(Deserialize)]
struct Rename {
    name: String,
}

async fn rename_label(
    State(app): AppState,
    Path(uuid): Path<String>,
    Json(body): Json<Rename>,
) -> Result<Json<serde_json::Value>, ApiError> {
    answer(app.store.rename_label(&uuid, &body.name).await)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct Move {
    parent_uuid: Option<String>,
}

async fn move_label(
    State(app): AppState,
    Path(uuid): Path<String>,
    Json(body): Json<Move>,
) -> Result<Json<serde_json::Value>, ApiError> {
    answer(
        app.store
            .move_label(&uuid, body.parent_uuid.as_deref())
            .await,
    )?;
    Ok(Json(json!({ "ok": true })))
}

async fn remove_label(
    State(app): AppState,
    Path(uuid): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let unfiled = answer(app.store.remove_label(&uuid).await)?;
    Ok(Json(json!({ "unfiled": unfiled })))
}

#[derive(Deserialize)]
struct Targets {
    targets: Vec<String>,
}

/// Everything said about each target. A contact's answer holds what was
/// said of every contact that is one person with it; where two of them
/// hold one of a kind a thing holds once (a rating, a filing under one
/// label), the survivor's own wins.
async fn about(
    State(app): AppState,
    Json(body): Json<Targets>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let people = people(&app, &body.targets).await?;
    let mut asked: Vec<String> = Vec::new();
    for t in &body.targets {
        asked.push(t.clone());
        asked.extend(people.get(t).into_iter().flatten().cloned());
    }
    let said = app.store.about(&asked).await.map_err(failed)?;
    let mut out = serde_json::Map::new();
    for t in &body.targets {
        let Some(name) = datalib_annotations::target_name(t) else {
            continue;
        };
        let theirs: BTreeSet<&String> = people.get(t).into_iter().flatten().collect();
        let survivor = people.get(t).and_then(|p| p.first());
        let mine: Vec<&Annotation> = said
            .iter()
            .filter(|a| a.target == name || theirs.contains(&a.target))
            .collect();
        out.insert(
            t.clone(),
            json!(one_person(mine, survivor.unwrap_or(&name))),
        );
    }
    Ok(Json(json!({ "about": out })))
}

/// What one person holds, from the annotations on every contact that is
/// them: comments all, and of a kind held once, the survivor's own where
/// it has one.
fn one_person<'a>(said: Vec<&'a Annotation>, survivor: &str) -> Vec<&'a Annotation> {
    let mut held: BTreeMap<(datalib_annotations::AnnotationKind, Option<&str>), &Annotation> =
        BTreeMap::new();
    let mut out: Vec<&Annotation> = Vec::new();
    for a in said {
        if !a.kind.one_per_thing() {
            out.push(a);
            continue;
        }
        let key = (a.kind, a.label_uuid.as_deref());
        match held.get(&key) {
            Some(h) if h.target == survivor => {}
            _ => {
                held.insert(key, a);
            }
        }
    }
    out.extend(held.into_values());
    out.sort_by(|a, b| {
        (a.kind, &a.decision.decided_at_utc).cmp(&(b.kind, &b.decision.decided_at_utc))
    });
    out
}

/// For each contact among `targets`, every contact that is one person
/// with it, the survivor first, as names; none for anything else, or on a
/// root without a contacts store.
async fn people(app: &App, targets: &[String]) -> Result<BTreeMap<String, Vec<String>>, ApiError> {
    let ids: Vec<(&String, String)> = targets
        .iter()
        .filter_map(|t| match datalib_uri::Name::parse(t) {
            Some(datalib_uri::Name::Contact { id }) => Some((t, id)),
            _ => None,
        })
        .collect();
    let mut out = BTreeMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let Some(reader) = datalib_contacts::read::ContactsReader::open(&app.root)
        .await
        .map_err(failed)?
    else {
        return Ok(out);
    };
    let contact = |id: &str| datalib_uri::Name::Contact { id: id.to_string() }.write();
    let mut failure = None;
    for (t, id) in ids {
        let found = match (reader.same_person(&id).await, reader.contact(&id).await) {
            (Ok(Some(all)), Ok(Some(survivor))) => Some((all, survivor.contact_id)),
            (Ok(_), Ok(_)) => None,
            (Err(e), _) | (_, Err(e)) => {
                failure = Some(e);
                break;
            }
        };
        if let Some((all, survivor)) = found {
            let mut names = vec![contact(&survivor)];
            names.extend(all.iter().filter(|i| **i != survivor).map(|i| contact(i)));
            out.insert(t.clone(), names);
        }
    }
    reader.close().await;
    match failure {
        Some(e) => Err(failed(e)),
        None => Ok(out),
    }
}

/// Each merged-away contact among `targets`, by name, and the name of the
/// contact it is now.
async fn survivors<'a>(
    app: &App,
    targets: impl Iterator<Item = &'a str>,
) -> Result<BTreeMap<String, String>, ApiError> {
    let targets: Vec<String> = targets.map(str::to_string).collect();
    Ok(people(app, &targets)
        .await?
        .into_iter()
        .filter_map(|(t, names)| {
            let survivor = names.into_iter().next()?;
            (survivor != t).then_some((t, survivor))
        })
        .collect())
}

#[derive(Deserialize)]
struct FileBody {
    targets: Vec<String>,
    #[serde(flatten)]
    label: LabelRef,
    #[serde(rename = "in")]
    applies: Option<bool>,
    #[serde(default)]
    shown_as: Option<ShownAs>,
}

/// What the targets are called: one name for them all, or each its own.
#[derive(Deserialize)]
#[serde(untagged)]
enum ShownAs {
    All(String),
    Each(Vec<Option<String>>),
}

/// The name of each of `n` targets; none given is none.
fn names_of(shown_as: &Option<ShownAs>, n: usize) -> Result<Vec<Option<&str>>, ApiError> {
    match shown_as {
        None => Ok(Vec::new()),
        Some(ShownAs::All(name)) => Ok(vec![Some(name); n]),
        Some(ShownAs::Each(names)) if names.len() == n => {
            Ok(names.iter().map(Option::as_deref).collect())
        }
        Some(ShownAs::Each(names)) => Err(refused(Refused(format!(
            "`shown_as` lists {} names for {n} targets",
            names.len()
        )))),
    }
}

async fn file(
    State(app): AppState,
    Json(body): Json<FileBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let shown_as = names_of(&body.shown_as, body.targets.len())?;
    let changed = answer(
        app.store
            .file(&body.targets, &body.label, body.applies, &shown_as)
            .await,
    )?;
    Ok(Json(json!({ "changed": changed })))
}

#[derive(Deserialize)]
struct RateBody {
    targets: Vec<String>,
    stars: Option<i64>,
    #[serde(default)]
    shown_as: Option<ShownAs>,
}

async fn rate(
    State(app): AppState,
    Json(body): Json<RateBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let shown_as = names_of(&body.shown_as, body.targets.len())?;
    let changed = answer(app.store.rate(&body.targets, body.stars, &shown_as).await)?;
    Ok(Json(json!({ "changed": changed })))
}

#[derive(Deserialize)]
struct PickBody {
    targets: Vec<String>,
    pick: Option<i64>,
    #[serde(default)]
    shown_as: Option<ShownAs>,
}

async fn pick(
    State(app): AppState,
    Json(body): Json<PickBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let shown_as = names_of(&body.shown_as, body.targets.len())?;
    let changed = answer(app.store.pick(&body.targets, body.pick, &shown_as).await)?;
    Ok(Json(json!({ "changed": changed })))
}

#[derive(Deserialize)]
struct CommentBody {
    target: String,
    text: String,
    #[serde(default)]
    shown_as: Option<String>,
}

async fn comment(
    State(app): AppState,
    Json(body): Json<CommentBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let uuid = answer(
        app.store
            .comment(&body.target, &body.text, body.shown_as.as_deref())
            .await,
    )?;
    Ok(Json(json!({ "annotation_uuid": uuid })))
}

#[derive(Deserialize)]
struct EditBody {
    text: String,
}

async fn edit_comment(
    State(app): AppState,
    Path(uuid): Path<String>,
    Json(body): Json<EditBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    answer(app.store.edit_comment(&uuid, &body.text).await)?;
    Ok(Json(json!({ "ok": true })))
}

async fn remove(
    State(app): AppState,
    Path(uuid): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    answer(app.store.remove(&uuid).await)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct RecentQuery {
    limit: Option<u32>,
}

async fn recent(
    State(app): AppState,
    Query(q): Query<RecentQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let got = app
        .store
        .recent(q.limit.unwrap_or(RECENT_LIMIT))
        .await
        .map_err(failed)?;
    Ok(Json(json!({ "annotations": got })))
}

async fn propose(
    State(app): AppState,
    Json(body): Json<Proposals>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let got = answer(app.store.propose(&body).await)?;
    Ok(Json(json!(got)))
}

async fn suggestions(State(app): AppState) -> Result<Json<serde_json::Value>, ApiError> {
    let got = app.store.suggestions().await.map_err(failed)?;
    Ok(Json(json!({ "suggestions": got })))
}

#[derive(Deserialize)]
struct ReviewBody {
    annotations: Vec<String>,
}

async fn confirm(
    State(app): AppState,
    Json(body): Json<ReviewBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let n = answer(app.store.review(&body.annotations, true).await)?;
    Ok(Json(json!({ "confirmed": n })))
}

async fn reject(
    State(app): AppState,
    Json(body): Json<ReviewBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let n = answer(app.store.review(&body.annotations, false).await)?;
    Ok(Json(json!({ "turned_down": n })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    async fn call(
        app: &Router,
        method: &str,
        path: &str,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let v = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        (status, v)
    }

    async fn served(root: &std::path::Path) -> (Router, Arc<App>) {
        let store = Store::open(root).await.unwrap();
        let app = Arc::new(App {
            store,
            root: root.to_path_buf(),
        });
        (routes(app.clone()), app)
    }

    const THREAD: &str = "datalib:node/7d000000-0000-4000-8000-000000000001";

    /// The whole loop over the routes: a person makes nested labels,
    /// files, rates, picks and comments; `POST /about` answers all of it;
    /// a refusal is a 409 saying why; an agent's suggestion waits until a
    /// person says Yes.
    #[tokio::test]
    async fn a_person_and_an_agent_annotate_through_the_routes() {
        let root = tempfile::tempdir().unwrap();
        let (router, app) = served(root.path()).await;
        let (s, made) = call(&router, "POST", "/labels", json!({"name": "Work"})).await;
        assert_eq!(s, StatusCode::OK, "{made}");
        let work = made["label_uuid"].as_str().unwrap().to_string();
        let (_, inner) = call(
            &router,
            "POST",
            "/labels",
            json!({"name": "Clients", "parent_uuid": work}),
        )
        .await;
        let clients = inner["label_uuid"].as_str().unwrap().to_string();
        let (s, why) = call(&router, "POST", "/labels", json!({"name": "work"})).await;
        assert_eq!(s, StatusCode::CONFLICT);
        assert!(why["error"].as_str().unwrap().contains("already called"));

        let (s, _) = call(
            &router,
            "POST",
            "/file",
            json!({"targets": [THREAD], "label_uuid": clients, "in": true}),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        call(
            &router,
            "POST",
            "/rate",
            json!({"targets": [THREAD], "stars": 4}),
        )
        .await;
        call(
            &router,
            "POST",
            "/pick",
            json!({"targets": [THREAD], "pick": 1}),
        )
        .await;
        let (_, c) = call(
            &router,
            "POST",
            "/comments",
            json!({"target": THREAD, "text": "Engage"}),
        )
        .await;
        assert!(c["annotation_uuid"].is_string());
        let (_, about) = call(&router, "POST", "/about", json!({"targets": [THREAD]})).await;
        let kinds: Vec<&str> = about["about"][THREAD]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["filing", "rating", "pick", "comment"]);
        assert_eq!(
            about["about"][THREAD][0]["label_path"],
            json!(["Work", "Clients"])
        );
        let (_, l) = call(&router, "GET", &format!("/label/{clients}"), json!(null)).await;
        assert_eq!(l["filed"][0]["target"], THREAD);

        let (_, got) = call(
            &router,
            "POST",
            "/proposals",
            json!({"agent": "sorter", "annotations": [
                {"target": "email:q@continuum.test", "kind": "filing", "role": "real", "value": 0}
            ]}),
        )
        .await;
        assert_eq!(got["written"], 1, "{got}");
        let (_, waiting) = call(&router, "GET", "/suggestions", json!(null)).await;
        let uuid = waiting["suggestions"][0]["annotation_uuid"]
            .as_str()
            .unwrap()
            .to_string();
        let said = app.store.said().await.unwrap();
        assert!(said
            .filed_out_of(datalib_annotations::Role::Real)
            .is_empty());
        let (_, yes) = call(
            &router,
            "POST",
            "/review/confirm",
            json!({"annotations": [uuid]}),
        )
        .await;
        assert_eq!(yes["confirmed"], 1);
        let said = app.store.said().await.unwrap();
        assert_eq!(
            said.filed_out_of(datalib_annotations::Role::Real)
                .into_iter()
                .collect::<Vec<_>>(),
            ["mailto:q@continuum.test"]
        );
    }

    /// Many things rated or given a thumb at once keep each its own name;
    /// a list of the wrong length is refused before anything is written.
    #[tokio::test]
    async fn many_targets_keep_a_name_each() {
        let root = tempfile::tempdir().unwrap();
        let (router, _) = served(root.path()).await;
        let other = "mailto:riker@enterprise.org";
        for (path, what, value) in [("/rate", "stars", 4), ("/pick", "pick", 1)] {
            let body = |names: serde_json::Value| {
                let mut body = json!({"targets": [THREAD, other], "shown_as": names});
                body[what] = json!(value);
                body
            };
            let (s, why) = call(&router, "POST", path, body(json!(["Warp core log"]))).await;
            assert_eq!(s, StatusCode::CONFLICT, "{path}");
            assert!(why["error"].as_str().unwrap().contains("1 names for 2"));
            let (s, done) = call(
                &router,
                "POST",
                path,
                body(json!(["Warp core log", "Riker"])),
            )
            .await;
            assert_eq!(s, StatusCode::OK, "{path}: {done}");
        }
        let (_, said) = call(
            &router,
            "POST",
            "/about",
            json!({"targets": [THREAD, other]}),
        )
        .await;
        for (target, name) in [(THREAD, "Warp core log"), (other, "Riker")] {
            let of = said["about"][target].as_array().unwrap();
            assert_eq!(of.len(), 2, "stars and a thumb: {said}");
            assert!(of.iter().all(|a| a["shown_as"] == name), "{said}");
        }
    }

    /// `GET /` lists every route the router serves, each with what calling
    /// it means.
    #[tokio::test]
    async fn the_route_list_is_what_the_router_serves() {
        let root = tempfile::tempdir().unwrap();
        let (router, _) = served(root.path()).await;
        let (_, listed) = call(&router, "GET", "/", json!(null)).await;
        let routes = listed["routes"].as_array().unwrap();
        assert_eq!(routes.len(), api().routes().len());
        assert!(routes
            .iter()
            .any(|r| r["path"] == "/proposals" && r["kind"] == "propose"));
        assert!(routes_help().contains("POST /file"));
    }
}
