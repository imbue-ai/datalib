//! Notion (official API) HTTP fixture synthesizer.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use datalib_etl::event_store::load_latest_by_key;
use datalib_etl_web::http::{HttpRequest, HttpService};
use datalib_etl_web::synthesize::{json_response, write_fixture, SynthesizeReport, Synthesizer};
use serde_json::{json, Value};

use crate::ingest::official::{query_body, search_body, BASE, PAGE_SIZE};
use crate::ingest::{
    ENTITY_ANCHOR_BLOCK, ENTITY_COMMENT, ENTITY_DATABASE, ENTITY_MARKDOWN, ENTITY_PAGE,
    ENTITY_SELF, ENTITY_USER,
};

pub struct NotionSynth {
    pub api_dir: PathBuf,
}

impl NotionSynth {
    pub fn new(api_dir: impl Into<PathBuf>) -> Self {
        Self {
            api_dir: api_dir.into(),
        }
    }
}

fn req_get(url: &str) -> HttpRequest {
    HttpRequest::get(HttpService::Notion, url).header("Accept", "application/json")
}

fn key_id(r: &Value) -> String {
    r.get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// The page or block a recorded page sits directly in.
fn parent_block(page: &Value) -> Option<String> {
    let parent = page.get("parent")?;
    ["page_id", "block_id"]
        .iter()
        .find_map(|k| parent.get(*k).and_then(Value::as_str))
        .map(String::from)
}

/// A page object as `GET /v1/blocks/{id}` answers for it.
fn page_as_block(page: &Value) -> Value {
    let title: String = page
        .get("properties")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|props| props.values())
        .filter(|p| p.get("type").and_then(Value::as_str) == Some("title"))
        .flat_map(|p| {
            p.get("title")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .filter_map(|t| {
            t.get("plain_text")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .collect();
    json!({
        "object": "block",
        "id": key_id(page),
        "type": "child_page",
        "child_page": {"title": title},
        "has_children": false,
        "created_time": page.get("created_time"),
        "last_edited_time": page.get("last_edited_time"),
        "parent": page.get("parent"),
    })
}

/// A database object as its parent's children list it.
fn database_as_block(db: &Value) -> Value {
    json!({
        "object": "block",
        "id": key_id(db),
        "type": "child_database",
        "child_database": {"title": plain_text(db.get("title"))},
        "has_children": false,
        "created_time": db.get("created_time"),
        "last_edited_time": db.get("last_edited_time"),
        "parent": db.get("parent"),
    })
}

/// The ids of a database's data sources.
fn data_source_ids(db: &Value) -> Vec<String> {
    db.get("data_sources")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|d| d.get("id").and_then(Value::as_str).map(String::from))
        .collect()
}

/// A data source as the search lists it: its database, and where that
/// database sits.
fn data_source_object(db: &Value, data_source_id: &str) -> Value {
    json!({
        "object": "data_source",
        "id": data_source_id,
        "created_time": db.get("created_time"),
        "last_edited_time": db.get("last_edited_time"),
        "title": db.get("title"),
        "parent": {"type": "database_id", "database_id": key_id(db)},
        "database_parent": db.get("parent"),
    })
}

/// The data source a recorded page is a row of.
fn row_of(page: &Value) -> Option<&str> {
    page.get("parent")?.get("data_source_id")?.as_str()
}

fn plain_text(rich_text: Option<&Value>) -> String {
    rich_text
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|t| t.get("plain_text").and_then(Value::as_str))
        .collect()
}

impl Synthesizer for NotionSynth {
    fn name(&self) -> &'static str {
        "notion"
    }

    fn synthesize(&self, out_root: &Path) -> Result<SynthesizeReport> {
        if !self.api_dir.is_dir() {
            return Ok(SynthesizeReport::default());
        }
        let mut count = 0usize;

        let pages = load_latest_by_key(&self.api_dir, ENTITY_PAGE, key_id)?;
        let bodies = load_latest_by_key(&self.api_dir, ENTITY_MARKDOWN, key_id)?;
        let comments = load_latest_by_key(&self.api_dir, ENTITY_COMMENT, key_id)?;
        let users = load_latest_by_key(&self.api_dir, ENTITY_USER, key_id)?;
        let anchors = load_latest_by_key(&self.api_dir, ENTITY_ANCHOR_BLOCK, key_id)?;
        let databases: Vec<Value> = load_latest_by_key(&self.api_dir, ENTITY_DATABASE, key_id)?
            .into_iter()
            .filter_map(|(_, rec)| rec.get("raw").cloned())
            .collect();

        // /pages/{id}
        let mut page_ids: Vec<String> = Vec::new();
        for (id, rec) in &pages {
            if id.is_empty() {
                continue;
            }
            page_ids.push(id.clone());
            let raw = rec.get("raw").cloned().unwrap_or(Value::Null);
            write_fixture(
                out_root,
                &req_get(&format!("{BASE}/pages/{id}")),
                &json_response(&raw),
            )?;
            count += 1;
        }
        page_ids.sort();

        // /blocks/{id} and /blocks/{id}/children — each page as the block
        // it is, and a page's sub-pages and databases as its children, so
        // a roots walk down finds what a recorded page's parent says sits
        // under it.
        let raws: Vec<Value> = pages
            .iter()
            .filter(|(id, _)| !id.is_empty())
            .filter_map(|(_, rec)| rec.get("raw").cloned())
            .collect();
        for raw in &raws {
            let id = key_id(raw);
            write_fixture(
                out_root,
                &req_get(&format!("{BASE}/blocks/{id}")),
                &json_response(&page_as_block(raw)),
            )?;
            let in_it = |c: &&Value| parent_block(c).as_deref() == Some(id.as_str());
            let children: Vec<Value> = raws
                .iter()
                .filter(in_it)
                .map(page_as_block)
                .chain(databases.iter().filter(in_it).map(database_as_block))
                .collect();
            write_fixture(
                out_root,
                &req_get(&format!(
                    "{BASE}/blocks/{id}/children?page_size={PAGE_SIZE}"
                )),
                &json_response(&json!({
                    "object": "list",
                    "results": children,
                    "has_more": false,
                    "next_cursor": Value::Null,
                })),
            )?;
            count += 2;
        }

        // /databases/{id}, and each of its data sources' rows: the
        // recorded pages whose parent names it.
        for db in &databases {
            let id = key_id(db);
            write_fixture(
                out_root,
                &req_get(&format!("{BASE}/databases/{id}")),
                &json_response(db),
            )?;
            count += 1;
            for source in data_source_ids(db) {
                let rows: Vec<&Value> = raws
                    .iter()
                    .filter(|p| row_of(p) == Some(source.as_str()))
                    .collect();
                let query = HttpRequest::post_json(
                    HttpService::Notion,
                    format!("{BASE}/data_sources/{source}/query"),
                    query_body(None).to_string().into_bytes(),
                )
                .header("Accept", "application/json");
                write_fixture(
                    out_root,
                    &query,
                    &json_response(&json!({
                        "object": "list",
                        "results": rows,
                        "has_more": false,
                        "next_cursor": Value::Null,
                    })),
                )?;
                count += 1;
            }
        }

        // POST /search — every page and every database's data sources in
        // one page of results, newest edit first, as the whole-workspace
        // mirror and roots mode both start from it.
        let mut listed: Vec<Value> = pages
            .iter()
            .filter(|(id, _)| !id.is_empty())
            .filter_map(|(_, rec)| rec.get("raw").cloned())
            .chain(databases.iter().flat_map(|db| {
                data_source_ids(db)
                    .into_iter()
                    .map(|source| data_source_object(db, &source))
            }))
            .collect();
        let edited = |v: &Value| {
            v.get("last_edited_time")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        listed.sort_by(|a, b| edited(b).cmp(&edited(a)).then(key_id(a).cmp(&key_id(b))));
        let search = HttpRequest::post_json(
            HttpService::Notion,
            format!("{BASE}/search"),
            search_body(None, false).to_string().into_bytes(),
        )
        .header("Accept", "application/json");
        write_fixture(
            out_root,
            &search,
            &json_response(&json!({
                "object": "list",
                "results": listed,
                "has_more": false,
                "next_cursor": Value::Null,
            })),
        )?;
        count += 1;

        // POST /search for the trash: nothing recorded is in it.
        let trash = HttpRequest::post_json(
            HttpService::Notion,
            format!("{BASE}/search"),
            search_body(None, true).to_string().into_bytes(),
        )
        .header("Accept", "application/json");
        write_fixture(
            out_root,
            &trash,
            &json_response(&json!({
                "object": "list",
                "results": [],
                "has_more": false,
                "next_cursor": Value::Null,
            })),
        )?;
        count += 1;

        // /pages/{id}/markdown — one per page. A page with no recorded
        // body still gets a fixture with empty markdown, which is the
        // common shape for a database row.
        let body_by_page: BTreeMap<String, Value> = bodies
            .iter()
            .filter_map(|(id, rec)| rec.get("raw").map(|r| (id.clone(), r.clone())))
            .collect();
        for pid in &page_ids {
            let body = body_by_page.get(pid).cloned().unwrap_or_else(|| {
                json!({
                    "object": "page_markdown",
                    "id": pid,
                    "markdown": "",
                    "truncated": false,
                    "unresolved_block_ids": [],
                })
            });
            write_fixture(
                out_root,
                &req_get(&format!("{BASE}/pages/{pid}/markdown")),
                &json_response(&body),
            )?;
            count += 1;
        }

        // Comments per page.
        let mut comments_by_page: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for pid in &page_ids {
            comments_by_page.entry(pid.clone()).or_default();
        }
        for (_, rec) in &comments {
            let Some(page_id) = rec.get("page_id").and_then(|v| v.as_str()) else {
                continue;
            };
            if let Some(raw) = rec.get("raw").cloned() {
                comments_by_page
                    .entry(page_id.to_string())
                    .or_default()
                    .push(raw);
            }
        }
        for (pid, items) in &comments_by_page {
            let url = format!("{BASE}/comments?block_id={pid}&page_size={PAGE_SIZE}");
            let body = json!({
                "object": "list",
                "results": items,
                "has_more": false,
                "next_cursor": Value::Null,
            });
            write_fixture(out_root, &req_get(&url), &json_response(&body))?;
            count += 1;
        }

        // /v1/users/{id} — resolved one at a time, because
        // `GET /v1/users` is unavailable to personal access tokens.
        for (id, rec) in &users {
            if id.is_empty() {
                continue;
            }
            let raw = rec.get("raw").cloned().unwrap_or(Value::Null);
            write_fixture(
                out_root,
                &req_get(&format!("{BASE}/users/{id}")),
                &json_response(&raw),
            )?;
            count += 1;
        }

        // /v1/users/me — who the token acts as, when one was recorded.
        for (_, rec) in load_latest_by_key(&self.api_dir, ENTITY_SELF, key_id)? {
            let raw = rec.get("raw").cloned().unwrap_or(Value::Null);
            write_fixture(
                out_root,
                &req_get(&format!("{BASE}/users/me")),
                &json_response(&raw),
            )?;
            count += 1;
        }

        // /v1/blocks/{id} — the blocks a comment hangs off.
        for (id, rec) in &anchors {
            if id.is_empty() {
                continue;
            }
            let raw = rec.get("raw").cloned().unwrap_or(Value::Null);
            write_fixture(
                out_root,
                &req_get(&format!("{BASE}/blocks/{id}")),
                &json_response(&raw),
            )?;
            count += 1;
        }

        Ok(SynthesizeReport {
            fixtures_written: count,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl::event_store::{diff_and_save, make_record};
    use datalib_etl_web::http::{fixture_key, HttpResponse};
    use serde_json::Map;
    use std::collections::HashMap;
    use std::fs;
    use tempfile::tempdir;

    fn write_event(api: &Path, entity: &str, key: Map<String, Value>, raw: Value) {
        let rec = make_record(key, raw);
        diff_and_save(api, entity, &[rec], &HashMap::new(), |r| r.to_string()).unwrap();
    }

    #[test]
    fn emits_page_markdown_and_comment_fixtures() {
        let d = tempdir().unwrap();
        let api = d.path().join("notion_api");
        fs::create_dir_all(&api).unwrap();

        let pid = "p1";
        let mut k = Map::new();
        k.insert("id".into(), json!(pid));
        write_event(
            &api,
            ENTITY_PAGE,
            k,
            json!({"id": pid, "object": "page", "parent": {"type": "workspace"}}),
        );

        let mut k = Map::new();
        k.insert("id".into(), json!(pid));
        write_event(
            &api,
            ENTITY_MARKDOWN,
            k,
            json!({"object": "page_markdown", "id": pid, "markdown": "# Hi\n", "truncated": false}),
        );

        let mut k = Map::new();
        k.insert("id".into(), json!("c1"));
        k.insert("page_id".into(), json!(pid));
        write_event(
            &api,
            ENTITY_COMMENT,
            k,
            json!({"id": "c1", "object": "comment", "discussion_id": "d1"}),
        );

        let out = d.path().join("fixtures");
        let report = NotionSynth::new(&api).synthesize(&out).unwrap();
        assert_eq!(
            report.fixtures_written, 7,
            "page + its block + its children + search + trash + markdown + comments"
        );

        for url in [
            format!("{BASE}/pages/{pid}"),
            format!("{BASE}/pages/{pid}/markdown"),
            format!("{BASE}/comments?block_id={pid}&page_size={PAGE_SIZE}"),
        ] {
            let path = out.join("notion").join(fixture_key(&req_get(&url)));
            assert!(path.exists(), "missing fixture for {url}");
        }
    }

    /// A page with no stored body still needs a markdown fixture —
    /// otherwise playback 404s on the majority of a real workspace,
    /// where most pages are database rows with no body at all.
    #[test]
    fn a_page_with_no_body_still_gets_an_empty_markdown_fixture() {
        let d = tempdir().unwrap();
        let api = d.path().join("notion_api");
        fs::create_dir_all(&api).unwrap();
        let pid = "row1";
        let mut k = Map::new();
        k.insert("id".into(), json!(pid));
        write_event(&api, ENTITY_PAGE, k, json!({"id": pid, "object": "page"}));

        let out = d.path().join("fixtures");
        NotionSynth::new(&api).synthesize(&out).unwrap();
        let path = out.join("notion").join(fixture_key(&req_get(&format!(
            "{BASE}/pages/{pid}/markdown"
        ))));
        assert!(path.exists(), "body-less page must still have a fixture");
        let resp: HttpResponse = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["markdown"], "");
    }
}
