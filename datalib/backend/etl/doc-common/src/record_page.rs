//! A page that is a document whose parts are nodes: a list of records, each
//! under its name in a box of its own. How the two are drawn and indexed.

use datalib_etl_render::blocks as page;
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::section::{msg_class, Section, PAGE_PART};
use datalib_etl_render::title::Title;
use datalib_handle::Handle;
use datalib_id::Identity;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::kinds::Kind;
use datalib_schema::problems::ProblemRow;
use datalib_schema::providers::Provider;
use datalib_schema::row_images::RowImage;

use crate::{drawn, Block, Inline, Marks};

/// What every page of a source shares.
#[derive(Clone, Copy)]
pub struct PageSource<'a> {
    pub source_id: &'a str,
    pub provider: Provider,
    pub source_label: &'a str,
    pub render_version: u32,
}

pub struct Page {
    pub itself: Node,
    /// What is on it, in page order.
    pub parts: Vec<Node>,
}

pub struct Node {
    pub id: Identity,
    pub kind: Kind,
    pub name: Option<String>,
    /// What opens it where it is from.
    pub url: Option<String>,
    /// Who made it, where it is someone's.
    pub by: Option<(String, Option<Handle>)>,
    pub created_at: Option<String>,
    pub modified_at: Option<String>,
    /// What it says under its name.
    pub says: Vec<Block>,
    pub images: Vec<RowImage>,
}

impl Node {
    /// No one's, and saying nothing yet.
    pub fn new(id: Identity, kind: Kind) -> Self {
        Node {
            id,
            kind,
            name: None,
            url: None,
            by: None,
            created_at: None,
            modified_at: None,
            says: Vec::new(),
            images: Vec::new(),
        }
    }

    fn data_node(&self, source_id: &str, under: &Lineage) -> DataNodeRow {
        DataNodeRow::new(&self.id.uuid, source_id, self.kind)
            .named(self.name.clone())
            .upstream(self.id.entity_kind, self.id.natural_key.clone(), None)
            .under(under)
    }

    /// A part of the page: its name, opening it where it is from, over what
    /// it says.
    fn drawn_in_list(&self) -> Vec<page::Block> {
        let heading = self.name.as_deref().map(|name| Block::Heading {
            level: 2,
            content: vec![match &self.url {
                Some(url) => linked(name, url),
                None => Inline::plain(name),
            }],
            id: None,
        });
        let all: Vec<Block> = heading
            .into_iter()
            .chain(self.says.iter().cloned())
            .collect();
        drawn(&all)
    }
}

pub fn linked(s: &str, href: &str) -> Inline {
    let marks = Marks {
        link: Some(href.to_string()),
        ..Marks::default()
    };
    Inline::Text(s.to_string(), marks)
}

/// `page`, of the render unit `key`, under `folder`.
pub fn rendered(
    source: PageSource<'_>,
    folder: &DataNodeRow,
    key: &str,
    page: Page,
) -> RenderedDocument {
    let Page { itself, parts } = page;
    let uuid = itself.id.uuid.clone();
    let name = itself.name.clone().unwrap_or_default();
    let node = itself.data_node(source.source_id, &Lineage::top().below(folder));
    let inside = Lineage::top().below(folder).below(&node);

    let says = drawn(&itself.says);
    let title = Title {
        text: &name,
        suffix: None,
        document_uuid: Some(&uuid),
        source_url: itself.url.as_deref(),
    };
    let head: Vec<page::Block> = std::iter::once(title.block())
        .chain(says.iter().cloned())
        .collect();
    let mut sections = vec![Section::says(Some(&uuid), head)];
    let mut problems: Vec<ProblemRow> = Vec::new();
    let row = |n: &Node, node: &DataNodeRow, words: String| {
        let (author, handle) = n.by.clone().unzip();
        DatalibNode::builder()
            .node(node)
            .provider(source.provider)
            .source_label(source.source_label)
            .created_at(n.created_at.clone())
            .modified_at(n.modified_at.clone())
            .author(author)
            .author_handle(handle.flatten().map(|h| h.as_str().to_string()))
            .source_url(n.url.clone())
            .words(words)
            .document_uuid(Some(uuid.clone()))
    };
    let mut rows: Vec<DatalibNode> = Vec::new();
    rows.extend(
        row(
            &itself,
            &node,
            format!("{name}\n{}", page::row_words(&says)),
        )
        .is_document(true)
        .item_count(Some(parts.len().max(1) as i64))
        .build_or_record(source.source_id, &uuid, &mut problems),
    );
    for (nth, part) in parts.iter().enumerate() {
        let says = part.drawn_in_list();
        let node = part
            .data_node(source.source_id, &inside)
            .sort_key(format!("{nth:08}"));
        rows.extend(
            row(part, &node, page::row_words(&says))
                .item_count(Some(1))
                .build_or_record(source.source_id, &uuid, &mut problems),
        );
        sections.push(Section::in_box(
            &part.id.uuid,
            msg_class(source.provider, &[PAGE_PART]),
            says,
        ));
    }

    let mut images: Vec<RowImage> = std::iter::once(&itself)
        .chain(&parts)
        .flat_map(|n| n.images.iter().cloned())
        .collect();
    images.sort();
    images.dedup();

    RenderedDocument {
        heading: None,
        text_hash_blake3: None,
        document_uuid: uuid.clone(),
        source_id: source.source_id.to_string(),
        render_unit_key: Some(key.to_string()),
        render_version: source.render_version,
        rows,
        front: Front::new()
            .name("name", &name)
            .plain("provider", source.provider)
            .text("source_label", source.source_label)
            .plain("document_uuid", &uuid)
            .text_if("created_at", itself.created_at.as_deref())
            .text_if("modified_at", itself.modified_at.as_deref())
            .text_if("source_url", itself.url.as_deref()),
        sections,
        edges: Vec::new(),
        contact: None,
        filings: Vec::new(),
        photos: Vec::new(),
        images,
        problems,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_render::kinds::FOLDER;
    use datalib_id::{IdNamespace, Minter};

    #[test]
    fn each_part_of_a_page_is_a_node_under_it_in_page_order() {
        let ids = Minter::unstamped(IdNamespace::Facebook);
        let id = |key: &str| ids.mint("src", "record", key.to_string(), None);
        let folder = DataNodeRow::new("folder", "src", FOLDER)
            .named(Some("Logs".into()))
            .place();
        let part = |name: &str, url: Option<&str>| Node {
            name: Some(name.into()),
            url: url.map(str::to_string),
            says: vec![Block::Para(vec![Inline::plain("Warp five.")])],
            ..Node::new(id(name), FOLDER)
        };
        let page = Page {
            itself: Node {
                name: Some("Helm".into()),
                ..Node::new(id("helm"), FOLDER)
            },
            parts: vec![
                part("Risa", Some("https://example.test/risa")),
                part("Labarre", None),
            ],
        };
        let source = PageSource {
            source_id: "src",
            provider: Provider::Facebook,
            source_label: "Test",
            render_version: 1,
        };
        let doc = rendered(source, &folder, "unit", page);
        let rows: Vec<_> = doc
            .rows
            .iter()
            .map(|r| (r.name.as_deref(), r.parent_uuid.as_deref(), r.is_document))
            .collect();
        let itself = doc.document_uuid.as_str();
        assert_eq!(
            rows,
            [
                (Some("Helm"), Some("folder"), true),
                (Some("Risa"), Some(itself), false),
                (Some("Labarre"), Some(itself), false),
            ]
        );
        assert!(doc.rows[1].sort_key < doc.rows[2].sort_key);
        let body = doc.body();
        assert!(
            body.contains("## [Risa](https://example.test/risa)"),
            "{body}"
        );
        assert!(body.contains("## Labarre"), "{body}");
    }
}
