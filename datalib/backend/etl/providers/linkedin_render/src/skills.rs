//! The skills on the account's profile (`Skills.csv`) as one document, a
//! section and a node for each skill, so that search finds one like
//! anything else the export holds.

use anyhow::Result;
use datalib_etl_organize::NodeParts;
use datalib_etl_render::blocks::{self, Block};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::indexed_markdown::DocumentSum;
use datalib_etl_render::node_parts::DocumentFacts;
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::section::{msg_class, Section};
use datalib_etl_render::title::Title;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::providers::Provider;

use crate::render::SOURCE_LABEL;
use crate::{ids, kinds};

const TITLE: &str = "LinkedIn skills";

fn document(source_id: &str) -> DataNodeRow {
    let id = ids::skills(source_id);
    DataNodeRow::new(&id.uuid, source_id, kinds::LINKEDIN_SKILLS)
        .named(Some(TITLE.to_string()))
        .upstream(id.entity_kind, id.natural_key, None)
}

fn of(source_id: &str, row: DatalibNode) -> NodeParts {
    NodeParts::of(DatalibNode {
        source_id: Some(source_id.to_string()),
        ..row
    })
}

/// The skill in the row `id`, among the others by its name.
pub fn skill(source_id: &str, id: &str, name: &str) -> Result<NodeParts> {
    let document = document(source_id);
    let id = ids::skill(source_id, id);
    let class = msg_class(Provider::Linkedin, &["linkedin-skill"]);
    let says = vec![Block::Para(vec![blocks::name(name)])];
    let after_title = OrderKey::default().number(1);
    let order = after_title.text(&name.to_lowercase()).text(&id.natural_key);
    let row = DatalibNode::builder()
        .uuid(id.uuid.clone())
        .provider(Provider::Linkedin)
        .kind(kinds::LINKEDIN_SKILL)
        .source_label(SOURCE_LABEL)
        .item_count(Some(1))
        .words(name)
        .upstream_id(Some(id.natural_key))
        .upstream_entity_kind(Some(id.entity_kind.to_string()))
        .document_uuid(Some(document.uuid.clone()))
        .lineage(&Lineage::top().below(&document))
        .build()?;
    Ok(NodeParts {
        section: Some(Section::in_box(&id.uuid, class, says).at(order)),
        ..of(source_id, row)
    })
}

/// The document's own node, `sum` being what the skills add up to.
pub fn skills(source_id: &str, sum: DocumentSum) -> Result<NodeParts> {
    let document = document(source_id);
    let uuid = document.uuid.as_str();
    let title = Title {
        text: TITLE,
        suffix: None,
        document_uuid: Some(uuid),
        source_url: None,
    };
    let front = Front::new()
        .name("name", TITLE)
        .plain("provider", Provider::Linkedin)
        .text("source_label", SOURCE_LABEL)
        .plain("document_uuid", uuid);
    let first = OrderKey::default().number(0);
    let row = DatalibNode::builder()
        .node(&document)
        .provider(Provider::Linkedin)
        .source_label(SOURCE_LABEL)
        .is_document(true)
        .item_count(Some(sum.item_count))
        .words(sum.words)
        .document_uuid(Some(uuid.to_string()))
        .build()?;
    Ok(NodeParts {
        section: Some(Section::says(Some(uuid), vec![title.block()]).at(first)),
        document: Some(DocumentFacts {
            front,
            ..DocumentFacts::default()
        }),
        ..of(source_id, row)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A skill is what the person typed: escaped on the page, as typed in
    /// the row search reads.
    #[test]
    fn a_skill_in_markup_renders_escaped() {
        let node = skill("li", "r1", "<script>x</script> & co").unwrap();
        let md = node.section.unwrap().md();
        assert!(
            md.contains("&lt;script&gt;x&lt;/script&gt; &amp; co"),
            "{md}"
        );
        assert_eq!(node.row.preview, "<script>x</script> & co");
    }
}
