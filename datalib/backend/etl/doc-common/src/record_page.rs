//! A page that is a document whose parts are nodes: a list of records, each
//! under its name in a box of its own. How the two are drawn and indexed.

use anyhow::{Context as _, Result};
use datalib_etl_render::blocks as page;
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::node_parts::{DocumentFacts, NodeParts};
use datalib_etl_render::order_key::OrderKey;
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

use crate::{drawn, Block, Inline, Marks};

/// What every page of a source shares.
#[derive(Clone, Copy)]
pub struct PageSource<'a> {
    pub source_id: &'a str,
    pub provider: Provider,
    pub source_label: &'a str,
}

pub struct Page {
    pub itself: Node,
    /// What is on it, in page order.
    pub parts: Vec<Node>,
}

impl Page {
    /// The nodes of a page under `folder` whose every part is known.
    pub fn nodes(self, source: PageSource<'_>, folder: &DataNodeRow) -> Result<Vec<NodeParts>> {
        let document = self.itself.id.uuid.clone();
        let itself = source.page(self.itself, folder, self.parts.len() as i64)?;
        let parts = self.parts.into_iter().enumerate();
        let parts =
            parts.map(|(n, part)| source.part(part, folder, &document, OrderKey::position(n)));
        std::iter::once(Ok(itself)).chain(parts).collect()
    }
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
    /// Its latitude and longitude, where it is somewhere.
    pub spot: Option<(f64, f64)>,
    /// What it says under its name.
    pub says: Vec<Block>,
    pub images: Vec<RowImage>,
    /// What of its record could not be read.
    pub problems: Vec<Problem>,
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
            spot: None,
            says: Vec::new(),
            images: Vec::new(),
            problems: Vec::new(),
        }
    }

    fn data_node(&self, source_id: &str, under: &Lineage, sort_key: Option<String>) -> DataNodeRow {
        DataNodeRow::new(&self.id.uuid, source_id, self.kind)
            .named(self.name.clone())
            .upstream(self.id.entity_kind, self.id.natural_key.clone(), None)
            .sort_key(sort_key)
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

impl PageSource<'_> {
    /// `n`'s row as `node`, in `document`, with the problems its record and
    /// its row have.
    fn row(
        &self,
        n: &Node,
        node: &DataNodeRow,
        document: &str,
        words: String,
        item_count: i64,
        problems: &mut Vec<ProblemRow>,
    ) -> Option<DatalibNode> {
        problems.extend(n.problems.iter().map(|p| {
            ProblemRow::new(
                self.source_id,
                Stage::Parse,
                Scope::Markdown(document),
                Some(&n.id.uuid),
                Severity::Warning,
                p.clone(),
            )
        }));
        let (author, handle) = n.by.clone().unzip();
        DatalibNode::builder()
            .node(node)
            .provider(self.provider)
            .source_label(self.source_label)
            .created_at(n.created_at.clone())
            .modified_at(n.modified_at.clone())
            .author(author)
            .author_handle(handle.flatten().map(|h| h.as_str().to_string()))
            .source_url(n.url.clone())
            .geo(n.spot)
            .words(words)
            .document_uuid(Some(document.to_string()))
            .is_document(n.id.uuid == document)
            .item_count(Some(item_count))
            .build_or_record(self.source_id, document, problems)
    }

    /// The page `itself` is: its row, its title over what it says, and its
    /// front matter.
    fn head(
        &self,
        itself: &Node,
        folder: &DataNodeRow,
        parts: i64,
        problems: &mut Vec<ProblemRow>,
    ) -> (Option<DatalibNode>, Section, Front) {
        let uuid = itself.id.uuid.as_str();
        let name = itself.name.as_deref().unwrap_or_default();
        let says = drawn(&itself.says);
        let words = format!("{name}\n{}", page::row_words(&says));
        let under = Lineage::top().below(folder);
        let node = itself.data_node(self.source_id, &under, None);
        let row = self.row(itself, &node, uuid, words, parts.max(1), problems);
        let title = Title {
            text: name,
            suffix: None,
            document_uuid: Some(uuid),
            source_url: itself.url.as_deref(),
        };
        let front = Front::new()
            .name("name", name)
            .plain("provider", self.provider)
            .text("source_label", self.source_label)
            .plain("document_uuid", uuid)
            .text_if("created_at", itself.created_at.as_deref())
            .text_if("modified_at", itself.modified_at.as_deref())
            .text_if("source_url", itself.url.as_deref());
        let says = std::iter::once(title.block()).chain(says).collect();
        (row, Section::says(Some(uuid), says), front)
    }

    /// `n`'s row and piece on the page `document`.
    fn item(
        &self,
        n: &Node,
        folder: &DataNodeRow,
        document: &str,
        sort_key: Option<String>,
        problems: &mut Vec<ProblemRow>,
    ) -> (Option<DatalibNode>, Section) {
        let says = n.drawn_in_list();
        let inside = Lineage {
            parent_uuid: Some(document.to_string()),
            place_uuid: Lineage::top().below(folder).place_uuid,
        };
        let node = n.data_node(self.source_id, &inside, sort_key);
        let row = self.row(n, &node, document, page::row_words(&says), 1, problems);
        let class = msg_class(self.provider, &[PAGE_PART]);
        (row, Section::in_box(&n.id.uuid, class, says))
    }

    fn node(
        &self,
        n: Node,
        row: Option<DatalibNode>,
        section: Section,
        problems: Vec<ProblemRow>,
    ) -> Result<NodeParts> {
        let row = row.with_context(|| format!("node {}: {problems:?}", n.id.uuid))?;
        Ok(NodeParts {
            section: Some(section),
            images: n.images,
            problems,
            ..NodeParts::of(DatalibNode {
                source_id: Some(self.source_id.to_string()),
                ..row
            })
        })
    }

    /// `itself` as the node of a page under `folder`, knowing nothing of
    /// what is on it but how many `parts` there are.
    pub fn page(&self, itself: Node, folder: &DataNodeRow, parts: i64) -> Result<NodeParts> {
        let mut problems = Vec::new();
        let (row, section, front) = self.head(&itself, folder, parts, &mut problems);
        // Before any part, whatever number its order starts with.
        let section = section.at(OrderKey::default().number(i64::MIN));
        let node = self.node(itself, row, section, problems)?;
        Ok(NodeParts {
            document: Some(DocumentFacts {
                front,
                ..DocumentFacts::default()
            }),
            ..node
        })
    }

    /// `n` as a node on the page `document`, which is under `folder`,
    /// knowing nothing of the rest of it.
    pub fn part(
        &self,
        n: Node,
        folder: &DataNodeRow,
        document: &str,
        order: OrderKey,
    ) -> Result<NodeParts> {
        let mut problems = Vec::new();
        // One with a date sorts by it among the others, as any node does.
        let sort_key = n.created_at.is_none().then(|| order.to_string());
        let (row, section) = self.item(&n, folder, document, sort_key, &mut problems);
        self.node(n, row, section.at(order), problems)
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
        };
        let nodes = page.nodes(source, &folder).unwrap();
        let rows: Vec<_> = nodes
            .iter()
            .map(|n| &n.row)
            .map(|r| (r.name.as_deref(), r.parent_uuid.as_deref(), r.is_document))
            .collect();
        let itself = nodes[0].uuid();
        assert_eq!(
            rows,
            [
                (Some("Helm"), Some("folder"), true),
                (Some("Risa"), Some(itself), false),
                (Some("Labarre"), Some(itself), false),
            ]
        );
        assert!(nodes[1].row.sort_key < nodes[2].row.sort_key);
        let says = |n: &NodeParts| n.section.as_ref().map(Section::md).unwrap_or_default();
        let (risa, labarre) = (says(&nodes[1]), says(&nodes[2]));
        assert!(
            risa.contains("## [Risa](https://example.test/risa)"),
            "{risa}"
        );
        assert!(labarre.contains("## Labarre"), "{labarre}");
        assert!(
            nodes[0].section.clone().unwrap().order_key
                < nodes[1].section.clone().unwrap().order_key
        );
        for node in nodes {
            node.checked().unwrap();
        }
    }
}
