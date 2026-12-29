//! Google Chat HTTP fixture synthesizer: a `world.json` saying what an
//! account can see becomes the response to every request a download of
//! it could send.
//!
//! ```json
//! {"spaces": [{…}],
//!  "members": {"spaces/<id>": [{…}]},
//!  "messages": {"spaces/<id>": [{…}]},
//!  "feeds": [{"space": "spaces/<id>", "from": "<RFC 3339>", "to": "<RFC 3339>",
//!             "events": [{…}], "no_chat_app": false}],
//!  "refused": ["spaces/<id>"],
//!  "files": {"<resourceName>": "<a file beside world.json>"}}
//! ```
//!
//! A membership whose `state` is `INVITED` is listed only to a request
//! that asks for invited members, as Google lists it.
//!
//! Messages may be in any order. A space in `refused` answers 403 for
//! its members and its change feed, and its messages as any other's: a direct
//! message with a deleted account. A feed answers only the window it
//! names, since the request names it; one with `no_chat_app` answers the
//! 404 Google gives when the OAuth client's project has no Chat app.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_etl_web::http::{HttpRequest, HttpResponse};
use datalib_etl_web::synthesize::{json_response, write_fixture, SynthesizeReport, Synthesizer};
use serde_json::{json, Value};

use crate::ingest::{api, times};

pub struct GoogleChatSynth {
    pub dir: PathBuf,
}

impl GoogleChatSynth {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }
}

impl Synthesizer for GoogleChatSynth {
    fn name(&self) -> &'static str {
        "google_chat"
    }

    fn synthesize(&self, out_root: &Path) -> Result<SynthesizeReport> {
        let path = self.dir.join("world.json");
        if !path.is_file() {
            return Ok(SynthesizeReport::default());
        }
        let text =
            std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        let world: Value =
            serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
        let mut files = BTreeMap::new();
        for (resource, name) in world["files"].as_object().into_iter().flatten() {
            let Some(name) = name.as_str() else {
                continue;
            };
            let bytes =
                std::fs::read(self.dir.join(name)).with_context(|| format!("read {name}"))?;
            files.insert(resource.clone(), bytes);
        }
        write_world(&world, &files, out_root)
    }
}

fn response(status: u16, body: Vec<u8>) -> HttpResponse {
    HttpResponse {
        status,
        headers: BTreeMap::new(),
        body,
        duration_ms: 0,
    }
}

/// Google's 403 for a space the account may not read, as the live API
/// answered it.
fn refused() -> HttpResponse {
    let body = json!({"error": {"code": 403, "status": "PERMISSION_DENIED",
        "message": "Permission denied to perform the requested action on the specified \
                    resource or the resource doesn't exist."}});
    response(403, serde_json::to_vec(&body).unwrap_or_default())
}

/// Google's 404 for a change feed when the OAuth client's project has no
/// Chat app, as the live API answered it.
fn no_chat_app() -> HttpResponse {
    let body = json!({"error": {"code": 404, "status": "NOT_FOUND",
        "message": "Google Chat app not found. To create a Chat app, you must turn on the \
                    Chat API and configure the app in the Google Cloud console."}});
    response(404, serde_json::to_vec(&body).unwrap_or_default())
}

fn name_of(v: &Value) -> Option<&str> {
    v.get("name").and_then(Value::as_str)
}

fn list<'a>(world: &'a Value, table: &str, space: &str) -> Vec<&'a Value> {
    world[table][space]
        .as_array()
        .into_iter()
        .flatten()
        .collect()
}

/// Every answer about `world`, and `files` by their resource names.
pub fn write_world(
    world: &Value,
    files: &BTreeMap<String, Vec<u8>>,
    out: &Path,
) -> Result<SynthesizeReport> {
    let mut count = 0;
    let mut put = |req: HttpRequest, resp: HttpResponse| -> Result<()> {
        count += 1;
        write_fixture(out, &req, &resp)
    };
    let spaces: Vec<&Value> = world["spaces"].as_array().into_iter().flatten().collect();
    put(
        api::spaces_request(None),
        json_response(&json!({"spaces": spaces})),
    )?;
    let refused_spaces: Vec<&str> = world["refused"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    for space in spaces.iter().filter_map(|s| name_of(s)) {
        let req = api::members_request(space, None);
        let invited_too = req.url.contains("showInvited=true");
        let listed: Vec<&Value> = list(world, "members", space)
            .into_iter()
            .filter(|m| invited_too || m["state"] != "INVITED")
            .collect();
        let members = match refused_spaces.contains(&space) {
            true => refused(),
            false => json_response(&json!({"memberships": listed})),
        };
        put(req, members)?;
        let messages = list(world, "messages", space);
        for (req, page) in pages(space, &messages) {
            put(req, json_response(&page))?;
        }
        for m in &messages {
            if let Some(name) = name_of(m) {
                put(api::message_request(name), json_response(m))?;
            }
        }
    }
    for feed in world["feeds"].as_array().into_iter().flatten() {
        let space = feed["space"].as_str().context("a feed names its space")?;
        let at = |key: &str| {
            feed[key]
                .as_str()
                .and_then(times::parse)
                .with_context(|| format!("a feed's `{key}` is an RFC 3339 time"))
        };
        let req = api::events_request(space, at("from")?, at("to")?, None);
        let resp = if refused_spaces.contains(&space) {
            refused()
        } else if feed["no_chat_app"] == json!(true) {
            no_chat_app()
        } else {
            json_response(&json!({"spaceEvents": feed["events"]}))
        };
        put(req, resp)?;
    }
    for (resource, bytes) in files {
        let req = api::media_request(resource, None)
            .with_context(|| format!("{resource} is not a media resource name"))?;
        put(req, response(200, bytes.clone()))?;
    }
    Ok(SynthesizeReport {
        fixtures_written: count,
    })
}

/// Every page of a space a walk can ask for: the newest, what was made
/// before each page's oldest message, and what was made before any one
/// message of a short space.
fn pages(space: &str, messages: &[&Value]) -> Vec<(HttpRequest, Value)> {
    let mut by_time: Vec<(u64, &Value)> = messages
        .iter()
        .filter_map(|m| Some((times::create_time(m)?, *m)))
        .collect();
    by_time.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
    let size = api::MESSAGES_PER_PAGE as usize;
    let before = |b: Option<u64>| -> Vec<&Value> {
        by_time
            .iter()
            .filter(|(t, _)| b.is_none_or(|b| *t < b))
            .take(size)
            .map(|(_, m)| *m)
            .collect()
    };
    let mut befores: Vec<Option<u64>> = vec![None];
    befores.extend(by_time.iter().map(|(t, _)| Some(*t)));
    befores.sort();
    befores.dedup();
    befores
        .into_iter()
        .map(|b| {
            let page = before(b);
            let body = match page.is_empty() {
                true => json!({}),
                false => json!({"messages": page}),
            };
            (api::messages_request(space, b), body)
        })
        .collect()
}
