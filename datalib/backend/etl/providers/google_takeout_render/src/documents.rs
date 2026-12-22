//! A document of the export that is not a conversation, as its node and
//! a node for each thing on it, and how the two are drawn and indexed.

use datalib_etl_doc_common::{drawn, Block, Inline, Marks};
use datalib_etl_render::blocks;
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::section::{msg_class, Section, PAGE_PART};
use datalib_etl_render::title::Title;
use datalib_handle::Handle;
use datalib_id::Identity;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::kinds::Kind;
use datalib_schema::problems::{Problem, ProblemRow, Scope, Severity, Stage};
use datalib_schema::providers::Provider;
use datalib_schema::row_images::RowImage;
use datalib_time::record_stamp_from_unix_millis_at;

use crate::feeds::{self, Row, ME};
use crate::ids;
use crate::places::Spot;
use crate::render::RENDER_VERSION;

pub struct Document {
    pub itself: Node,
    /// What is on it, in page order.
    pub parts: Vec<Node>,
}

#[derive(Clone, Copy)]
pub enum Author {
    Me,
    /// One of Google's models, by the name of its product.
    Model(&'static str),
}

impl Author {
    fn shown(self) -> &'static str {
        match self {
            Author::Me => ME,
            Author::Model(name) => name,
        }
    }

    fn handle(self) -> Option<String> {
        match self {
            Author::Me => Some(Handle::me().as_str().to_string()),
            Author::Model(_) => None,
        }
    }
}

pub struct Node {
    pub id: Identity,
    pub kind: Kind,
    pub name: Option<String>,
    /// What opens it at Google.
    pub url: Option<String>,
    pub spot: Option<Spot>,
    pub by: Author,
    pub created_at: Option<String>,
    pub modified_at: Option<String>,
    /// Where it comes among nodes that have no time of their own.
    pub position: Option<usize>,
    /// What it says under its name.
    pub says: Vec<Block>,
    pub images: Vec<RowImage>,
    pub problems: Vec<Problem>,
}

pub fn linked_text(s: &str, href: &str) -> Inline {
    let marks = Marks {
        link: Some(href.to_string()),
        ..Marks::default()
    };
    Inline::Text(s.to_string(), marks)
}

/// The node of `row`, whose uuid carries its date, and that date.
pub fn dated(
    source_id: &str,
    kind: &'static str,
    row: &Row,
    problems: &mut Vec<Problem>,
) -> (Identity, Option<String>) {
    let ms = feeds::stamp_ms(row, problems);
    let at = record_stamp_from_unix_millis_at(ms, None, ids::STAMP_PRECISION);
    (ids::feed_item(source_id, kind, &row.id, ms), at)
}

impl Node {
    /// By the account, and saying nothing yet.
    pub fn new(id: Identity, kind: Kind) -> Self {
        Node {
            id,
            kind,
            name: None,
            url: None,
            spot: None,
            by: Author::Me,
            created_at: None,
            modified_at: None,
            position: None,
            says: Vec::new(),
            images: Vec::new(),
            problems: Vec::new(),
        }
    }

    fn node(&self, source_id: &str, under: &Lineage) -> DataNodeRow {
        DataNodeRow::new(&self.id.uuid, source_id, self.kind)
            .named(self.name.clone())
            .upstream(self.id.entity_kind, self.id.natural_key.clone(), None)
            .sort_key(self.position.map(|n| format!("{n:08}")))
            .under(under)
    }

    /// A part of the page: its name, opening it where it is from, over what
    /// it says.
    fn drawn_in_list(&self) -> Vec<blocks::Block> {
        let heading = self.name.as_deref().map(|name| Block::Heading {
            level: 2,
            content: vec![match &self.url {
                Some(url) => linked_text(name, url),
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

/// `document` under the node of Google's `product`.
pub fn rendered(source_id: &str, product: &str, key: &str, document: Document) -> RenderedDocument {
    let Document { itself, parts } = document;
    let uuid = itself.id.uuid.clone();
    let name = itself.name.clone().unwrap_or_default();
    let under = crate::render::product_node(source_id, product);
    let node = itself.node(source_id, &Lineage::top().below(&under));
    let inside = Lineage::top().below(&under).below(&node);

    let says = drawn(&itself.says);
    let title = Title {
        text: &name,
        suffix: None,
        document_uuid: Some(&uuid),
        source_url: itself.url.as_deref(),
    };
    let head: Vec<blocks::Block> = std::iter::once(title.block())
        .chain(says.iter().cloned())
        .collect();
    let mut sections = vec![Section::says(Some(&uuid), head)];
    let mut problems: Vec<ProblemRow> = Vec::new();
    let row = |n: &Node, node: &DataNodeRow, words: String| {
        DatalibNode::builder()
            .node(node)
            .provider(Provider::GoogleTakeout)
            .source_label(product)
            .created_at(n.created_at.clone())
            .modified_at(n.modified_at.clone())
            .author(Some(n.by.shown().to_string()))
            .author_handle(n.by.handle())
            .source_url(n.url.clone())
            .geo(n.spot.map(|s| s.coordinates()))
            .words(words)
            .document_uuid(Some(uuid.clone()))
    };
    let mut rows: Vec<DatalibNode> = Vec::new();
    rows.extend(
        row(
            &itself,
            &node,
            format!("{name}\n{}", blocks::row_words(&says)),
        )
        .is_document(true)
        .item_count(Some(parts.len().max(1) as i64))
        .build_or_record(source_id, &uuid, &mut problems),
    );
    for part in &parts {
        let says = part.drawn_in_list();
        rows.extend(
            row(
                part,
                &part.node(source_id, &inside),
                blocks::row_words(&says),
            )
            .item_count(Some(1))
            .build_or_record(source_id, &uuid, &mut problems),
        );
        sections.push(Section::in_box(
            &part.id.uuid,
            msg_class(Provider::GoogleTakeout, &[PAGE_PART]),
            says,
        ));
    }
    for n in std::iter::once(&itself).chain(&parts) {
        problems.extend(n.problems.iter().map(|p| {
            ProblemRow::new(
                source_id,
                Stage::Parse,
                Scope::Markdown(&uuid),
                Some(&n.id.uuid),
                Severity::Warning,
                p.clone(),
            )
        }));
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
        source_id: source_id.to_string(),
        render_unit_key: Some(key.to_string()),
        render_version: RENDER_VERSION,
        rows,
        front: Front::new()
            .name("name", &name)
            .plain("provider", Provider::GoogleTakeout)
            .text("source_label", product)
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
