//! The skills on the export owner's profile (`Skills.csv`) as one
//! document, a section and a node per skill, so a skill is found by
//! search like anything else the export holds.

use anyhow::{Context, Result};
use datalib_etl::progress::Progress;
use datalib_etl_render::blocks::{self, Block};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::{changed_rows, Input, Inputs, RenderUnit};
use datalib_etl_render::parts;
use datalib_etl_render::section::{msg_class, Section};
use datalib_etl_render::title::Title;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::problems::{Outcome, Problem, ProblemRow, Reason, Scope, Stage};
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::ids;
use crate::processor::{FeedOutcome, Source};
use crate::render::{field, narrow_docs, nonempty, RENDER_VERSION};
use datalib_etl_linkedin::ingest::{db_path_for, RawDb};

pub const TABLE: &str = "skills";
const SOURCE_LABEL: &str = "LinkedIn";
const TITLE: &str = "LinkedIn skills";

/// The skills document and the rows it read.
pub struct SkillsDoc {
    pub doc: RenderedDocument,
    pub inputs: Vec<Input>,
}

pub fn render_skills(
    source: &Source<'_>,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<FeedOutcome> {
    let db_path = db_path_for(source.raw_dir);
    if !db_path.exists() {
        return Ok(FeedOutcome::default());
    }
    let Some((rows, changed, new_head)) = tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async {
            // Read at a commit: this store belongs to the download step, and
            // nothing committed means nothing to render from.
            let Some(db) = RawDb::open_reader(&db_path, source.range.pin).await? else {
                return Ok(None);
            };
            let pin = db.pin().expect("a reader is pinned at open").clone();
            let rows =
                datalib_etl::doltlite_raw::load_payloads_with_id_if_present(db.pool(), TABLE)
                    .await
                    .context("load skills")?;
            let changed = changed_rows(db.pool(), source.range, &pin, &[TABLE]).await?;
            // Closed, not dropped: the next open of this store is a
            // second connection until this one is actually gone.
            db.close().await;
            Ok::<_, anyhow::Error>(Some((rows, changed, pin.commit().to_string())))
        })
    })?
    else {
        return Ok(FeedOutcome::default());
    };

    let mut docs: Vec<SkillsDoc> = build(source.name, &rows).into_iter().collect();
    let mut outcome = narrow_docs(&mut docs, doc_key, changed, source.range, new_head);
    for SkillsDoc { doc, inputs } in docs {
        outcome.render_units.push(RenderUnit {
            key: doc.document_uuid.clone(),
            inputs,
        });
        on_doc_complete(doc)?;
        progress.inc(1);
    }
    Ok(outcome)
}

fn doc_key(d: &SkillsDoc) -> (&str, &[Input]) {
    (d.doc.document_uuid.as_str(), d.inputs.as_slice())
}

/// The one skills document, or `None` when the export lists no skill.
pub fn build(source_id: &str, rows: &[(String, Value)]) -> Option<SkillsDoc> {
    if rows.is_empty() {
        return None;
    }
    let inputs = Inputs::default();
    for (row_id, _) in rows {
        inputs.read(TABLE, row_id);
    }
    let doc_id = ids::skills(source_id);

    let mut skills: Vec<(&str, &str)> = Vec::new();
    let mut problems = Vec::new();
    for (row_id, p) in rows {
        match nonempty(field(p, "Name")) {
            Some(name) => skills.push((row_id.as_str(), name)),
            None => problems.push(ProblemRow::new(
                source_id,
                Stage::Render,
                Scope::Markdown(&doc_id.uuid),
                None,
                Outcome::Dropped,
                Problem::explained(
                    Reason::NoIdentity,
                    Some("Name".to_string()),
                    "a row of Skills.csv with no name",
                ),
                Some(RENDER_VERSION),
            )),
        }
    }
    skills.sort_by_key(|(_, name)| name.to_lowercase());

    // The one document is read together, and each skill sits in it.
    let node = DataNodeRow::new(&doc_id.uuid, source_id, crate::kinds::LINKEDIN_SKILLS)
        .named(Some(TITLE.to_string()))
        .upstream(doc_id.entity_kind, doc_id.natural_key.clone(), None);
    let in_doc = Lineage::top().below(&node);
    let opening = parts::opening(ids::skills_opening(source_id), source_id, &in_doc);
    let mut sections = vec![Section::says(Some(&opening.uuid), head(&doc_id))];
    let mut rows_out: Vec<DatalibNode> = DatalibNode::builder()
        .node(&opening)
        .provider(Provider::Linkedin)
        .source_label(SOURCE_LABEL)
        .words(TITLE)
        .document_uuid(Some(doc_id.uuid.clone()))
        .build_or_record(source_id, TABLE, RENDER_VERSION, &mut problems)
        .into_iter()
        .collect();
    for (index, (row_id, name)) in skills.iter().enumerate() {
        let id = ids::skill(source_id, row_id);
        sections.push(Section::in_box(
            &id.uuid,
            msg_class(Provider::Linkedin, &["linkedin-skill"]),
            vec![Block::Para(vec![blocks::name(*name)])],
        ));
        let row = DatalibNode::builder()
            .uuid(id.uuid.clone())
            .provider(Provider::Linkedin)
            .kind(crate::kinds::LINKEDIN_SKILL)
            .source_label(SOURCE_LABEL)
            .item_count(Some(1))
            .message_index(Some(index as i64))
            .words(*name)
            .upstream_id(Some(id.natural_key.clone()))
            .upstream_entity_kind(Some(id.entity_kind.to_string()))
            .document_uuid(Some(doc_id.uuid.clone()))
            .lineage(&in_doc)
            .build_or_record(source_id, row_id, RENDER_VERSION, &mut problems);
        rows_out.extend(row);
    }
    let names: Vec<&str> = skills.iter().map(|(_, name)| *name).collect();
    let doc_row = DatalibNode::builder()
        .node(&node)
        .provider(Provider::Linkedin)
        .source_label(SOURCE_LABEL)
        .is_document(true)
        .item_count(Some(skills.len() as i64))
        .words(names.join("\n"))
        .document_uuid(Some(doc_id.uuid.clone()))
        .build_or_record(source_id, TABLE, RENDER_VERSION, &mut problems);
    rows_out.splice(0..0, doc_row);

    Some(SkillsDoc {
        doc: RenderedDocument {
            heading: None,
            document_uuid: doc_id.uuid.clone(),
            source_id: source_id.to_string(),
            render_unit_key: Some(doc_id.uuid.clone()),
            render_version: RENDER_VERSION,
            rows: rows_out,
            sections,
            text_hash_blake3: None,
            edges: Vec::new(),
            contact: None,
            filings: Vec::new(),
            photos: Vec::new(),
            images: Vec::new(),
            problems,
            front: front(&doc_id),
        },
        inputs: inputs.declared(),
    })
}

/// The document's front matter.
fn front(doc_id: &datalib_id::Identity) -> Front {
    Front::new()
        .name("name", TITLE)
        .plain("provider", Provider::Linkedin)
        .text("source_label", SOURCE_LABEL)
        .plain("document_uuid", &doc_id.uuid)
}

fn head(doc_id: &datalib_id::Identity) -> Vec<Block> {
    let title = Title {
        text: TITLE,
        suffix: None,
        document_uuid: Some(&doc_id.uuid),
        source_url: None,
    };
    vec![title.block()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn skill_rows(names: &[&str]) -> Vec<(String, Value)> {
        names
            .iter()
            .map(|n| (n.to_string(), json!({ "Name": n })))
            .collect()
    }

    /// Each skill is a section of the one document and a row of its own
    /// that search finds by the skill's name.
    #[test]
    fn every_skill_is_a_section_and_a_row() {
        let rows = skill_rows(&["Tactical Analysis", "Diplomacy"]);
        let SkillsDoc { doc, inputs } = build("li", &rows).unwrap();
        let kinds: Vec<(&str, &str)> = doc
            .rows
            .iter()
            .map(|r| (r.kind.as_str(), r.preview.as_str()))
            .collect();
        assert_eq!(
            kinds,
            [
                (
                    crate::kinds::LINKEDIN_SKILLS.label(),
                    "Diplomacy Tactical Analysis"
                ),
                ("Opening", "LinkedIn skills"),
                (crate::kinds::LINKEDIN_SKILL.label(), "Diplomacy"),
                (crate::kinds::LINKEDIN_SKILL.label(), "Tactical Analysis"),
            ]
        );
        assert_eq!(
            doc.rows.iter().filter(|r| r.is_document).count(),
            1,
            "one document row"
        );
        let keyed: Vec<&str> = doc
            .sections
            .iter()
            .filter_map(|s| s.uuid.as_deref())
            .collect();
        assert_eq!(
            keyed,
            [&doc.rows[1].uuid, &doc.rows[2].uuid, &doc.rows[3].uuid]
        );
        let diplomacy = &datalib_etl_render::section::join(&doc.sections[1..2]);
        let uuid = &doc.rows[2].uuid;
        assert!(
            diplomacy.starts_with(&format!(
                "<div id=\"m-{uuid}\" data-section-uuid=\"{uuid}\" class=\"msg"
            )),
            "{diplomacy}"
        );
        assert_eq!(inputs.len(), 2, "both rows declared: {inputs:?}");
        assert_eq!(doc.rows[0].parent_uuid, None);
        for skill in &doc.rows[1..] {
            assert_eq!(
                skill.parent_uuid.as_deref(),
                Some(doc.rows[0].uuid.as_str())
            );
            assert_eq!(
                skill.document_uuid.as_deref(),
                Some(doc.rows[0].uuid.as_str())
            );
        }
    }

    /// A skill is what the person typed: escaped on the page, as typed in
    /// the row search reads.
    #[test]
    fn a_skill_in_markup_renders_escaped() {
        let rows = skill_rows(&["<script>x</script> & co"]);
        let doc = build("li", &rows).unwrap().doc;
        let md = &doc.sections[1].md();
        assert!(
            md.contains("&lt;script&gt;x&lt;/script&gt; &amp; co"),
            "{md}"
        );
        assert_eq!(doc.rows[2].preview, "<script>x</script> & co");
    }

    #[test]
    fn no_skills_is_no_document() {
        assert!(build("li", &[]).is_none());
    }

    #[test]
    fn a_skill_with_no_name_is_dropped_on_record() {
        let mut rows = skill_rows(&["Diplomacy"]);
        rows.push(("hash".to_string(), json!({ "Name": " " })));
        let doc = build("li", &rows).unwrap().doc;
        assert_eq!(doc.rows.len(), 3, "the document, its opening and Diplomacy");
        assert_eq!(doc.problems.len(), 1);
    }
}
