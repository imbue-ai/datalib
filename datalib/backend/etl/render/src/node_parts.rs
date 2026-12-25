//! One node and all that is stored of it alone: its row, what it says in
//! its document, and what hangs off it. Everything a render store or the
//! grid index holds is written from these, so what one message costs does
//! not depend on its chat. A source that still renders a document whole has
//! it taken apart here ([`RenderedDocument::into_parts`]).

use std::collections::{BTreeMap, HashMap};
use std::ops::Deref;

use anyhow::{bail, ensure, Context, Result};
use datalib_contact_schema::NormalizedContact;
use datalib_photo_schema::NormalizedPhoto;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::edges::EdgeRow;
use datalib_schema::node_filings::FilingRow;
use datalib_schema::problems::ProblemRow;
use datalib_schema::providers::Provider;
use datalib_schema::row_images::RowImage;

use crate::front_matter::Front;
use crate::grid_index::{first_repeated, RenderedDocument, RenderedNode};
use crate::order_key::OrderKey;
use crate::processor::Emitted;
use crate::section::Section;

#[derive(Debug, Clone)]
pub struct NodeParts {
    /// Its `document_uuid` is the document it is in: its own for a
    /// document, none for a place such as a folder.
    pub row: DatalibNode,
    /// What it says, at the key it sorts by among its document's nodes,
    /// which no other of them has.
    pub section: Option<Section>,
    pub edges: Vec<EdgeRow>,
    pub filings: Vec<FilingRow>,
    pub images: Vec<RowImage>,
    /// How far the account has read in this document or place, as the key
    /// of the last piece read or the start of it
    /// (`node_renders.read_through`).
    pub read_through: Option<OrderKey>,
    /// There just when the node is a document.
    pub document: Option<DocumentFacts>,
    pub problems: Vec<ProblemRow>,
}

/// What only a document's own node has.
#[derive(Debug, Clone, Default)]
pub struct DocumentFacts {
    pub front: Front,
    /// The `<h1>` its reader draws ([`RenderedDocument::heading`]).
    pub heading: Option<String>,
    pub contact: Option<Box<NormalizedContact>>,
    pub photos: Vec<NormalizedPhoto>,
}

impl NodeParts {
    /// A node that is only its row.
    pub fn of(row: DatalibNode) -> Self {
        NodeParts {
            row,
            section: None,
            edges: Vec::new(),
            filings: Vec::new(),
            images: Vec::new(),
            read_through: None,
            document: None,
            problems: Vec::new(),
        }
    }

    /// A node in no document: a folder, a channel, an account.
    pub fn place(node: &DataNodeRow, provider: Provider, source_label: &str) -> Result<Self> {
        let row = crate::grid_index::nodes::node_row(node, provider, source_label.to_string());
        let row = row.with_context(|| format!("node {} makes no row", node.uuid))?;
        Ok(NodeParts::of(row))
    }

    pub fn uuid(&self) -> &str {
        &self.row.uuid
    }

    pub fn document_uuid(&self) -> Option<&str> {
        self.row.document_uuid.as_deref()
    }

    /// The document it is in, or itself where it is in none.
    pub fn owner(&self) -> &str {
        self.document_uuid().unwrap_or(self.uuid())
    }

    /// The node with its uuid after the key it sorts by, so that those a
    /// source puts at one key go by uuid.
    pub fn apart(mut self) -> Self {
        let uuid = self.row.uuid.as_str();
        if let Some(section) = &mut self.section {
            section.order_key = section.order_key.take().map(|key| key.text(uuid));
        }
        self
    }

    /// The node as the store takes it: its names cleaned, and what it says
    /// replaced, with a problem, where it cannot be drawn. An error where it
    /// is not one node's.
    pub fn checked(mut self) -> Result<Checked> {
        self.check()
            .with_context(|| format!("node {}", self.row.uuid))?;
        crate::names::clean_row(&mut self.row);
        for edge in &mut self.edges {
            crate::names::clean_edge(edge);
        }
        if let Some(facts) = &mut self.document {
            if let Some(contact) = &mut facts.contact {
                crate::names::clean_contact(contact);
            }
            for photo in &mut facts.photos {
                crate::names::clean_photo(photo);
            }
        }
        if let (Some(document), Some(section)) = (&self.row.document_uuid, &mut self.section) {
            let source = self.row.source_id.as_deref().unwrap_or_default();
            let problem = crate::trial::make_drawable(source, document, section);
            self.problems.extend(problem);
        }
        Ok(Checked(self))
    }

    fn check(&self) -> Result<()> {
        let NodeParts {
            row,
            section,
            edges,
            filings,
            images,
            read_through,
            document,
            problems,
        } = self;
        let uuid = row.uuid.as_str();
        ensure!(
            row.source_id.as_deref().is_some_and(|s| !s.is_empty()),
            "it names no source"
        );
        let own = row.document_uuid.as_deref() == Some(uuid);
        ensure!(
            row.is_document == own && document.is_some() == own,
            "a node marked is_document is in itself and has a document's facts, \
             and nothing else does"
        );
        if own {
            ensure!(
                row.item_count.is_some(),
                "it is a document and has no item_count; every renderer says how many \
                 things its document holds"
            );
        }
        ensure!(
            read_through.is_none() || own || row.document_uuid.is_none(),
            "it is a piece of a document, and says how far that is read"
        );
        let Some(in_document) = &row.document_uuid else {
            ensure!(
                section.is_none() && edges.is_empty() && filings.is_empty() && images.is_empty(),
                "it is in no document, and says or links something"
            );
            return Ok(());
        };
        if let Some(section) = section {
            ensure!(
                section.uuid.as_deref() == Some(uuid),
                "what it says is {:?}'s",
                section.uuid
            );
            ensure!(section.order_key.is_some(), "what it says has no order key");
        }
        let is_from = |anchor: Option<&str>| anchor.map_or(own, |a| a == uuid);
        if let Some(e) = edges
            .iter()
            .find(|e| e.src_document_uuid != *in_document || !is_from(e.src_anchor_uuid.as_deref()))
        {
            bail!("its edge {} is from another node", e.edge_uuid);
        }
        if let Some(f) = filings
            .iter()
            .find(|f| f.document_uuid != *in_document || f.node_uuid != uuid)
        {
            bail!("its filing under {} is another node's", f.under_uuid);
        }
        ensure!(
            images.iter().all(|i| i.row_uuid == uuid),
            "an image it carries is another node's"
        );
        ensure!(
            problems.iter().all(|p| p.scope_key == *in_document),
            "a problem it has is another document's"
        );
        Ok(())
    }
}

/// A node [`NodeParts::checked`] has passed.
#[derive(Debug, Clone)]
pub struct Checked(NodeParts);

impl Deref for Checked {
    type Target = NodeParts;
    fn deref(&self) -> &NodeParts {
        &self.0
    }
}

impl From<Checked> for NodeParts {
    fn from(checked: Checked) -> Self {
        checked.0
    }
}

impl Checked {
    /// A node as a render store gave it back, which took it checked.
    pub(crate) fn read_back(node: NodeParts) -> Self {
        Checked(node)
    }

    pub fn take_problems(&mut self) -> Vec<ProblemRow> {
        std::mem::take(&mut self.0.problems)
    }
}

impl RenderedDocument {
    /// The document as its nodes: none where it has no rows. Refused where a
    /// row is another document's, or a piece, an edge or an image is no one
    /// node's.
    pub fn into_parts(self) -> Result<Vec<NodeParts>> {
        if self.rows.is_empty() {
            return Ok(Vec::new());
        }
        self.is_one_document()?;
        let keys = crate::section::order_keys(&self.document_uuid, &self.sections)?;
        let document = self.document_uuid;
        let mut parts: Vec<NodeParts> = self.rows.into_iter().map(NodeParts::of).collect();
        let at: HashMap<String, usize> = parts
            .iter()
            .enumerate()
            .map(|(i, p)| (p.row.uuid.clone(), i))
            .collect();
        let of = |uuid: Option<&str>| {
            let i = uuid.and_then(|u| at.get(u)).copied();
            i.with_context(|| format!("document {document}: {uuid:?} is none of its nodes"))
        };
        for (section, key) in self.sections.into_iter().zip(keys) {
            let i = of(section.uuid.as_deref())?;
            parts[i].section = Some(section.at(key));
        }
        for edge in self.edges {
            let from = edge.src_anchor_uuid.as_deref().unwrap_or(&document);
            parts[of(Some(from))?].edges.push(edge);
        }
        for filing in self.filings {
            parts[of(Some(&filing.node_uuid))?].filings.push(filing);
        }
        for image in self.images {
            parts[of(Some(&image.row_uuid))?].images.push(image);
        }
        for problem in self.problems {
            let about = problem.item_uuid.as_deref().filter(|u| at.contains_key(*u));
            parts[of(about.or(Some(&document)))?].problems.push(problem);
        }
        for part in &mut parts {
            part.row.source_id = Some(self.source_id.clone());
        }
        parts[of(Some(&document))?].document = Some(DocumentFacts {
            front: self.front,
            heading: self.heading,
            contact: self.contact,
            photos: self.photos,
        });
        Ok(parts)
    }

    fn is_one_document(&self) -> Result<()> {
        let document = &self.document_uuid;
        ensure!(
            !self.source_id.is_empty(),
            "document {document} names no source: its renderer must set \
             `RenderedDocument::source_id` to its group's id"
        );
        let nodes: Vec<&str> = self.rows.iter().map(|r| r.uuid.as_str()).collect();
        if let Some(twice) = first_repeated(&nodes) {
            bail!("document {document} has two rows with the uuid {twice}");
        }
        let stray = |r: &&DatalibNode| r.document_uuid.as_deref() != Some(document);
        if let Some(r) = self.rows.iter().find(stray) {
            bail!(
                "row {} of document {document} names {:?} as its document",
                r.uuid,
                r.document_uuid
            );
        }
        ensure!(
            self.rows.iter().any(|r| r.is_document),
            "document {document}: none of its {} rows is marked is_document",
            self.rows.len()
        );
        let strays = crate::section::not_node_bodies(document, &self.sections, &nodes);
        ensure!(
            strays.is_empty(),
            "document {document} has pieces that are not one node's body: {}",
            strays.join("; ")
        );
        Ok(())
    }

    /// The document those of `parts` that are in it make, for a diff, which
    /// compares documents.
    pub fn of_parts(
        document_uuid: &str,
        render_version: u32,
        parts: impl IntoIterator<Item = NodeParts>,
    ) -> Result<Self> {
        let mut facts = None;
        let mut out = RenderedDocument {
            document_uuid: document_uuid.to_string(),
            source_id: String::new(),
            render_unit_key: Some(document_uuid.to_string()),
            render_version,
            rows: Vec::new(),
            sections: Vec::new(),
            front: Front::default(),
            heading: None,
            edges: Vec::new(),
            filings: Vec::new(),
            contact: None,
            photos: Vec::new(),
            images: Vec::new(),
            problems: Vec::new(),
        };
        let mut sections: BTreeMap<OrderKey, Section> = BTreeMap::new();
        for part in parts {
            if let Some(section) = part.section {
                let key = section.order_key.clone().unwrap_or_default();
                sections.insert(key, section);
            }
            out.edges.extend(part.edges);
            out.filings.extend(part.filings);
            out.images.extend(part.images);
            out.problems.extend(part.problems);
            facts = part.document.or(facts);
            out.rows.push(part.row);
        }
        let facts = facts
            .with_context(|| format!("document {document_uuid}: its nodes came without its own"))?;
        // Its own row first, as a renderer hands it.
        out.rows.sort_by_key(|r| !r.is_document);
        out.source_id = out.rows[0].source_id.clone().unwrap_or_default();
        out.sections = sections.into_values().collect();
        out.front = facts.front;
        out.heading = facts.heading;
        out.contact = facts.contact;
        out.photos = facts.photos;
        Ok(out)
    }
}

impl TryFrom<RenderedNode> for NodeParts {
    type Error = anyhow::Error;

    fn try_from(n: RenderedNode) -> Result<Self> {
        let mut place = NodeParts::place(&n.node, n.provider, &n.source_label)?;
        place.row.diff_status = n.diff_status.map(|s| s.as_str().to_string());
        Ok(place)
    }
}

/// What made a node, as `node_renders` keeps it of a document or a place.
#[derive(Debug, Clone, Default)]
pub(crate) struct Maker {
    /// `None` for a source whose nodes are each made on their own.
    pub render_unit_key: Option<String>,
    pub render_version: u32,
}

/// All there is to be under one uuid, in place of all there was: a document
/// with its nodes, a place, or nothing.
pub(crate) struct Whole {
    pub uuid: String,
    pub maker: Maker,
    pub parts: Vec<Checked>,
    pub problems: Vec<ProblemRow>,
}

impl Whole {
    pub fn nothing(uuid: &str) -> Self {
        Whole {
            uuid: uuid.to_string(),
            maker: Maker::default(),
            parts: Vec::new(),
            problems: Vec::new(),
        }
    }
}

impl TryFrom<Emitted> for Whole {
    type Error = anyhow::Error;

    fn try_from(out: Emitted) -> Result<Self> {
        let uuid = out.owner().to_string();
        let maker = Maker {
            render_unit_key: out.render_unit_key().map(str::to_string),
            render_version: out.render_version(),
        };
        let (parts, mut problems) = match out {
            Emitted::Document(mut md) => {
                let problems = std::mem::take(&mut md.problems);
                (md.into_parts()?, problems)
            }
            Emitted::Node(n) => (vec![n.try_into()?], Vec::new()),
        };
        let mut parts = parts
            .into_iter()
            .map(NodeParts::checked)
            .collect::<Result<Vec<_>>>()
            .with_context(|| format!("document {uuid}"))?;
        problems.extend(parts.iter_mut().flat_map(Checked::take_problems));
        Ok(Whole {
            uuid,
            maker,
            parts,
            problems,
        })
    }
}
