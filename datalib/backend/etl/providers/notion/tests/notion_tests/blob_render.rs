//! Render-side attachment behaviour, and the incrementality canary.

use std::collections::HashMap;

use datalib_etl::progress::Progress;
use datalib_etl_notion_render::render::parse::ParsedNotion;
use datalib_etl_notion_render::render::render::render_notion;
use datalib_etl_render::section::join;
use serde_json::json;

const SLOT: &str = "https://prod-files-secure.s3.us-west-2.amazonaws.com/ws/8b76f77e/image.png";

fn page(id: &str, title: &str) -> serde_json::Value {
    json!({
        "id": id,
        "object": "page",
        "parent": {"type": "workspace"},
        "properties": {"title": {"type": "title", "title": [{"plain_text": title}]}},
        "created_time": "2026-01-01T00:00:00.000Z",
        "last_edited_time": "2026-01-01T00:00:00.000Z",
    })
}

/// Each document's markdown.
fn render(parsed: &ParsedNotion) -> Vec<String> {
    let mut emitted = Vec::new();
    {
        let mut on_doc = |md: datalib_etl_render::grid_index::RenderedMarkdown| {
            emitted.push(join(&md.sections));
            Ok(())
        };
        render_notion(
            parsed,
            "notion",
            "notion/ingest",
            &Progress::noop(),
            &mut on_doc,
        )
        .unwrap();
    }
    emitted
}

/// An upload is linked by its key whether or not its bytes are held, so
/// the page is the same before and after they land. Its upstream slot is
/// unsigned and would load nothing: Notion serves an upload only behind a
/// signature that lasts about an hour.
#[test]
fn an_upload_is_linked_by_its_key_not_its_slot() {
    let pid = "11111111-2222-3333-4444-555555555555";
    let parsed = ParsedNotion {
        pages: vec![page(pid, "Test page")],
        markdown_by_page: [(pid.to_string(), format!("# Hi\n\n![shot]({SLOT})\n"))]
            .into_iter()
            .collect(),
        comments: vec![],
        ..Default::default()
    };
    let md = &render(&parsed)[0];
    let key = datalib_blob_store::ref_address("notion/ingest", "notion_attachments", SLOT);
    assert!(md.contains(&format!("![shot]({key})")), "{md}");
    assert!(!md.contains(SLOT), "the unsigned slot is not a link: {md}");
}

/// A database row's properties are its content — most of a real
/// workspace has no body at all, so a body-less page must still render
/// something.
#[test]
fn a_body_less_page_still_renders() {
    let pid = "33333333-2222-3333-4444-555555555555";
    let mut p = page(pid, "A row");
    p["properties"]["Status"] = json!({"type": "select", "select": {"name": "Active"}});
    let parsed = ParsedNotion {
        pages: vec![p],
        markdown_by_page: HashMap::new(),
        comments: vec![],
        ..Default::default()
    };
    let md = &render(&parsed)[0];
    assert!(md.contains("| Status | Active |"), "{md}");
}
