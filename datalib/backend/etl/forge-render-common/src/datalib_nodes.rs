//! The `datalib_nodes` for one change request's document: its own row,
//! the parts of it Datalib composes ([`Parts`]), then one per comment in
//! the order the document shows them. A row that
//! will not validate is dropped and recorded on `problems` rather than
//! failing the source's render — see `DatalibNodeBuilder::build_or_record`.

use datalib_etl_render::words::of_markdown;
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::problems::ProblemRow;
use datalib_schema::search_terms::{SearchTerm, SearchTermKind};

use crate::markdown::Parts;
use crate::tree::Tree;
use crate::{ordered, ChangeRequest, Comment, ForgeProfile};

pub(crate) fn rows_for(
    profile: &ForgeProfile,
    cr: &ChangeRequest,
    comments: &[&Comment],
    stanza: &str,
    tree: &Tree,
    parts: &Parts,
    problems: &mut Vec<ProblemRow>,
) -> Vec<DatalibNode> {
    let version = profile.render_version;

    let comments: Vec<&Comment> = ordered(comments).flat().collect();
    let mut rows: Vec<DatalibNode> = Vec::new();
    let (full, short) = (cr.reference(profile), cr.short_reference(profile));
    let mut called = vec![
        // Its title alone, for `subject:`, which takes a whole name.
        SearchTerm::new(SearchTermKind::Title, &cr.title),
        SearchTerm::new(SearchTermKind::Reference, &full),
    ];
    if short != full {
        called.push(SearchTerm::new(SearchTermKind::Reference, short));
    }
    rows.extend(
        DatalibNode::builder()
            .node(&tree.own)
            .provider(profile.provider)
            .source_label(profile.source_label)
            .is_document(true)
            .item_count(Some(1 + comments.len() as i64))
            .created_at(cr.created_at.clone())
            .modified_at(cr.updated_at.clone())
            .author(cr.author.clone())
            .author_handle(cr.author_handle.as_ref().map(|h| h.as_str().to_string()))
            .words(
                format!("{}\n\n{}", cr.title, of_markdown(&cr.body).text)
                    .trim_end()
                    .to_string(),
            )
            .source_url(cr.url.clone())
            .document_uuid(Some(cr.uuid.clone()))
            .build_or_record(stanza, &cr.uuid, version, problems)
            .map(|mut row| {
                row.set_supplied_terms(called);
                row
            }),
    );

    for part in &parts.nodes {
        let builder = DatalibNode::builder()
            .node(part)
            .provider(profile.provider)
            .source_label(profile.source_label)
            .document_uuid(Some(cr.uuid.clone()));
        let builder = if parts.description.as_deref() == Some(part.uuid.as_str()) {
            builder
                .created_at(cr.created_at.clone())
                .modified_at(cr.updated_at.clone())
                .author(cr.author.clone())
                .author_handle(cr.author_handle.as_ref().map(|h| h.as_str().to_string()))
                .words(of_markdown(&cr.body).text)
                .source_url(cr.url.clone())
        } else {
            builder.words(part.name.clone().unwrap_or_default())
        };
        rows.extend(builder.build_or_record(stanza, &cr.uuid, version, problems));
    }

    for (idx, c) in comments.into_iter().enumerate() {
        rows.extend(
            DatalibNode::builder()
                .uuid(c.uuid.clone())
                .provider(profile.provider)
                .kind(c.kind)
                .source_label(profile.source_label)
                .item_count(Some(1))
                .created_at(c.created_at.clone())
                // Both forges stamp `updated_at` on every comment, equal
                // to `created_at` until it is edited; only an edit is a
                // change.
                .modified_at(
                    c.updated_at
                        .clone()
                        .filter(|u| c.created_at.as_ref() != Some(u)),
                )
                .author(c.author.clone())
                .author_handle(c.author_handle.as_ref().map(|h| h.as_str().to_string()))
                .message_index(Some(idx as i64))
                .words(of_markdown(&c.body).text)
                .source_url(c.url.clone())
                .upstream_id(Some(c.external_id.to_string()))
                .upstream_entity_kind(Some(c.entity_kind.to_string()))
                .document_uuid(Some(cr.uuid.clone()))
                .lineage(parts.comment_at.get(&c.uuid).unwrap_or(&tree.inside))
                .build_or_record(stanza, &cr.uuid, version, problems),
        );
    }
    rows
}
