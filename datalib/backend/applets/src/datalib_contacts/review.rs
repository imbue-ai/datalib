//! The contacts app's review routes: an agent proposes links and
//! contacts in one batch; a person says Yes or No to each suggestion.
//! `datalib_contacts::review` holds the rules.

use axum::{extract::State, response::Json};
use datalib_contacts::review::Proposals;
use serde::Deserialize;
use serde_json::json;

use super::ContactsApi;
use super::{refused, ApiError, AppState};
use crate::route_list::{RouteKind, Verb};

pub(super) fn add_routes(api: ContactsApi) -> ContactsApi {
    use RouteKind::{Person, Propose, Read};
    use Verb::{Get, Post};
    api.add(
        Post,
        "/proposals",
        Propose,
        "an agent's batch, one commit: `{agent, run?, contacts: [{contact_id?, name?, handles, \
         reason?, confidence?}]}`, a confidence 0 to 1. Answers `{contacts_created, linked, \
         skipped: [{what, why}]}`. Labels are the Annotations app's: a batch carrying them is \
         refused",
        propose,
    )
    .add(
        Get,
        "/review/items",
        Read,
        "the review as plain records: every contact with anything an agent proposed, and who \
         said so",
        review_items,
    )
    .add(
        Get,
        "/suggestions",
        Read,
        "`{suggestions}`: what agents suggested that waits for the person, least sure first: \
         each a new contact or handles for an existing one, with the `subject` that \
         `/review/confirm` (Yes) and `/review/reject` (No) take. None of it is a contact or a \
         link anything else reads until Yes",
        suggestions,
    )
    .add(
        Post,
        "/review/confirm",
        Person,
        "`{subjects}`, each a handle or `contact:<id>`: agree with everything an agent proposed",
        confirm,
    )
    .add(
        Post,
        "/review/reject",
        Person,
        "`{subjects}`: turn down everything an agent proposed",
        reject,
    )
    .add(
        Get,
        "/not_linked",
        Read,
        "every handle a person took off a contact, newest first",
        not_linked,
    )
}

async fn propose(
    State(store): AppState,
    Json(body): Json<Proposals>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let got = store.propose(&body).await.map_err(refused)?;
    Ok(Json(json!(got)))
}

async fn review_items(State(store): AppState) -> Result<Json<serde_json::Value>, ApiError> {
    let items = store.review().await.map_err(refused)?;
    Ok(Json(json!({ "items": items })))
}

async fn suggestions(State(store): AppState) -> Result<Json<serde_json::Value>, ApiError> {
    let suggestions = store.suggestions().await.map_err(refused)?;
    Ok(Json(json!({ "suggestions": suggestions })))
}

async fn not_linked(State(store): AppState) -> Result<Json<serde_json::Value>, ApiError> {
    let rows = store.turned_down().await.map_err(refused)?;
    Ok(Json(json!({ "not_linked": rows })))
}

#[derive(Deserialize)]
struct SubjectsBody {
    subjects: Vec<String>,
}

async fn confirm(
    State(store): AppState,
    Json(body): Json<SubjectsBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let n = store.confirm(&body.subjects).await.map_err(refused)?;
    Ok(Json(json!({ "confirmed": n })))
}

async fn reject(
    State(store): AppState,
    Json(body): Json<SubjectsBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let n = store.reject(&body.subjects).await.map_err(refused)?;
    Ok(Json(json!({ "turned_down": n })))
}
