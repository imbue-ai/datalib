//! What a Doc, a Sheet or a deck says, as the nodes of one document: its
//! newest capture cut at its headings and at the comments made on it.
//! TRANSLATE.md says what becomes what.

use std::collections::{BTreeMap, HashMap};
use std::io::Read as _;
use std::ops::Range;

use anyhow::Context as _;
use datalib_etl_contact_common::{kinds::CONTACT, ContactRenderProfile};
use datalib_etl_doc_common::outline::{outline_of, Document, Heading, HeadingNodes};
use datalib_etl_doc_common::{drawn, Block};
use datalib_etl_google_drive::ingest::api::kind_of_mime;
use datalib_etl_google_drive_config::FileKind;
use datalib_etl_organize::NodeParts;
use datalib_etl_render::blocks::{self, note};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::kinds::{FOLDER, HEADING};
use datalib_etl_render::node_parts::DocumentFacts;
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::parts;
use datalib_etl_render::section::{msg_class, Section, PAGE_PART};
use datalib_etl_render::title::{first_line_name, Title};
use datalib_handle::Handle;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::{DatalibNode, DatalibNodeBuilder};
use datalib_schema::kinds::Kind;
use datalib_schema::node_filings::FilingRow;
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::comments::{self, str_at, Thread};
use crate::doc::DocBody;
use crate::{doc, ids, kinds, sheet, slide, unsupported};

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are rendered again.
pub const RENDER_VERSION: u32 = 26;

pub const SOURCE_LABEL: &str = "Google Drive";

/// What a file that renders is: a Doc, a Sheet or a deck.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rendered {
    Doc,
    Sheet,
    Deck,
}

impl Rendered {
    /// `None` for a type of file Drive is not mirrored for.
    pub fn of_mime(mime: Option<&str>) -> Option<Self> {
        Some(match mime.and_then(kind_of_mime)? {
            FileKind::Document => Rendered::Doc,
            FileKind::Spreadsheet => Rendered::Sheet,
            FileKind::Presentation => Rendered::Deck,
        })
    }

    fn noun(self) -> &'static str {
        match self {
            Rendered::Doc => "Doc",
            Rendered::Sheet => "Sheet",
            Rendered::Deck => "deck",
        }
    }

    fn kind(self) -> Kind {
        match self {
            Rendered::Doc => kinds::GOOGLE_DOC,
            Rendered::Sheet => kinds::GOOGLE_SHEET,
            Rendered::Deck => kinds::GOOGLE_SLIDES,
        }
    }

    fn comment_kind(self) -> Kind {
        match self {
            Rendered::Doc => kinds::GOOGLE_DOC_COMMENT,
            Rendered::Sheet => kinds::GOOGLE_SHEET_COMMENT,
            Rendered::Deck => kinds::GOOGLE_SLIDES_COMMENT,
        }
    }

    /// Where the native JSON names the file's title.
    fn title_pointer(self) -> &'static str {
        match self {
            Rendered::Doc | Rendered::Deck => "/title",
            Rendered::Sheet => "/properties/title",
        }
    }
}

pub fn folder(source_id: &str, id: &str, name: Option<String>) -> DataNodeRow {
    let node = DataNodeRow::new(ids::folder(source_id, id).uuid, source_id, FOLDER);
    let node = node.named(name).upstream(ids::KIND_FOLDER, id, None);
    node.place()
}

pub fn drive(source_id: &str, id: &str, name: String) -> DataNodeRow {
    let uuid = ids::drive(source_id, id).uuid;
    let node = DataNodeRow::new(uuid, source_id, kinds::SHARED_DRIVE);
    let node = node.named(name).upstream(ids::KIND_DRIVE, id, None);
    node.place()
}

pub fn people_profile() -> ContactRenderProfile {
    ContactRenderProfile {
        provider: Provider::GoogleDrive,
        source_label: SOURCE_LABEL.to_string(),
        contact_kind: CONTACT,
        contact_entity_kind: ids::KIND_USER,
        render_version: RENDER_VERSION,
    }
}

/// One file as its newest capture has it, before its comments are put in.
pub struct Page {
    source_id: String,
    file_id: String,
    kind: Rendered,
    url: Option<String>,
    /// Its listing entry.
    entry: Value,
    title: String,
    body: DocBody,
    /// Why its text is not there.
    lost: Option<Problem>,
    document: Document,
    headings: HeadingNodes,
    /// What each block says, for a comment to find the one it is on.
    texts: Vec<String>,
}

/// The gzipped JSON of a capture, unpacked.
fn unpack(native: Result<&[u8], &str>) -> Result<Value, Box<Problem>> {
    let lost = |reason, why: &str| Box::new(Problem::field("native", reason, why));
    let native = native.map_err(|why| lost(Reason::BlobMissing, why))?;
    let unreadable = |why: String| lost(Reason::Undeserializable, &why);
    let mut json = Vec::new();
    let mut gzip = flate2::read::GzDecoder::new(native);
    let read = gzip.read_to_end(&mut json);
    read.map_err(|e| unreadable(format!("not gzip: {e}")))?;
    serde_json::from_slice(&json).map_err(|e| unreadable(format!("not JSON: {e}")))
}

/// The text from block `at` on, before the threads after that block; those
/// tied to no text come last. The document's own text is before them all.
fn text_at(at: Option<usize>) -> OrderKey {
    let block = at.map_or(i64::MAX, |block| block as i64 + 1);
    OrderKey::default().number(block).number(0)
}

fn threads_after(at: Option<usize>) -> OrderKey {
    let block = at.map_or(i64::MAX, |block| block as i64 + 1);
    OrderKey::default().number(block).number(1)
}

const UNPLACED: &str = "Comments not tied to the text";

impl Page {
    /// `native` is the capture's own bytes, or why there are none, and
    /// `images` the address of each image it holds, by where the JSON names
    /// it.
    pub fn of(
        source_id: &str,
        file_id: &str,
        kind: Rendered,
        entry: &Value,
        native: Result<&[u8], &str>,
        images: &HashMap<String, String>,
    ) -> Page {
        let native = unpack(native);
        let mut body = match (&native, kind) {
            (Ok(native), Rendered::Doc) => doc::convert(native, images),
            (Ok(native), Rendered::Sheet) => sheet::convert(native),
            (Ok(native), Rendered::Deck) => slide::convert(native, images),
            (Err(_), _) => DocBody::default(),
        };
        if native.is_err() {
            let what = kind.noun();
            let missing = note(format!("The text of this {what} is not in the mirror."));
            body.blocks.push(Block::Page(missing));
        }
        let titled = native.as_ref().ok();
        let titled = titled.and_then(|n| n.pointer(kind.title_pointer())?.as_str());
        let title = entry.get("name").and_then(Value::as_str).or(titled);
        let title = title.unwrap_or("(untitled)").to_string();
        let id = ids::file(source_id, file_id);
        let node = DataNodeRow::new(&id.uuid, source_id, kind.kind())
            .named(Some(title.clone()))
            .upstream(id.entity_kind, id.natural_key, None);
        // What is in it does not depend on where it is itself.
        let document = Document::new(node, &Lineage::top());
        let headings = headings(source_id, file_id, kind, &body.blocks, &document);
        let texts = body.blocks.iter().map(|b| comments::squash(&b.text()));
        Page {
            source_id: source_id.to_string(),
            file_id: file_id.to_string(),
            kind,
            url: str_at(entry, "webViewLink").map(String::from),
            entry: entry.clone(),
            title,
            texts: texts.collect(),
            lost: native.err().map(|why| *why),
            body,
            document,
            headings,
        }
    }

    fn uuid(&self) -> &str {
        &self.document.node.uuid
    }

    /// The block a comment made on `quote` follows.
    fn holding(&self, quote: Option<&str>) -> Option<usize> {
        comments::place(quote?, &self.texts)
    }

    /// `row` as a node of this document, saying `section`.
    fn part(&self, row: DatalibNodeBuilder, section: Section) -> anyhow::Result<NodeParts> {
        let mut problems = Vec::new();
        let row = row
            .provider(Provider::GoogleDrive)
            .source_label(SOURCE_LABEL)
            .document_uuid(Some(self.uuid().to_string()))
            .build_or_record(&self.source_id, self.uuid(), &mut problems);
        let row = row.with_context(|| format!("file {}: {problems:?}", self.file_id))?;
        Ok(NodeParts {
            section: Some(section),
            problems,
            ..NodeParts::of(DatalibNode {
                source_id: Some(self.source_id.clone()),
                ..row
            })
        })
    }

    /// The document's nodes, sitting `at` and filed under `filings`, cut
    /// after each block one of its `comments` follows: the title and the
    /// text above the first heading are the document's own, a heading's part
    /// up to the first thread in it is the heading's, and the text that goes
    /// on after a thread is a part named for that thread.
    pub fn parts(
        &self,
        at: &Lineage,
        filings: Vec<FilingRow>,
        comments: &[(String, Value)],
    ) -> anyhow::Result<Vec<NodeParts>> {
        // The last of the threads after each block, as they are drawn.
        let mut last: BTreeMap<Option<usize>, (&str, &str)> = BTreeMap::new();
        for (key, says) in comments {
            let block = self.holding(comments::quote(says).as_deref());
            let created = str_at(says, "createdTime").unwrap_or_default();
            let thread = (created, comments::comment_id(key));
            let latest = last.entry(block).or_insert(thread);
            *latest = thread.max(*latest);
        }

        let blocks = &self.body.blocks;
        let starts = |i: &usize| {
            *i == 0 || self.headings.starting_at(*i).is_some() || last.contains_key(&Some(i - 1))
        };
        let starts: Vec<usize> = (0..blocks.len()).filter(starts).collect();
        let ends = starts.iter().skip(1).copied().chain([blocks.len()]);
        let mut pieces: Vec<Range<usize>> = starts
            .iter()
            .copied()
            .zip(ends)
            .map(|(s, e)| s..e)
            .collect();
        let opens =
            |piece: &Range<usize>| piece.start == 0 && self.headings.starting_at(0).is_none();
        let own = match pieces.first() {
            Some(first) if opens(first) => pieces.remove(0),
            _ => 0..0,
        };

        let mut out = vec![self.own(at, filings, own)?];
        for (node, whole) in self.headings.parts(blocks.len()) {
            let first = pieces.iter().find(|p| p.start == whole.start);
            let says = drawn(&blocks[first.context("a heading opens a piece")?.clone()]);
            let class = msg_class(Provider::GoogleDrive, &[PAGE_PART]);
            let section = Section::in_box(&node.uuid, class, says).at(text_at(Some(whole.start)));
            let row = DatalibNode::builder().node(node);
            out.push(self.part(row.words(text_of(&blocks[whole])), section)?);
        }
        for piece in pieces {
            if self.headings.starting_at(piece.start).is_some() {
                continue;
            }
            let (_, thread) = last[&Some(piece.start - 1)];
            let text = text_of(&blocks[piece.clone()]);
            let holding = self
                .headings
                .outline
                .iter()
                .rposition(|h| h.at <= piece.start);
            let sort_key = format!("{:010}.{:010}", holding.map_or(0, |i| i + 1), piece.start);
            let name = first_line_name(&text).unwrap_or_else(|| "Text".to_string());
            let id = ids::part(&self.source_id, &self.file_id, &["after", thread]);
            let within = self.headings.holding(piece.start, &self.document);
            let node = parts::named(id, &self.source_id, within, &name, &sort_key);
            let section = Section::says(Some(&node.uuid), drawn(&blocks[piece.clone()]));
            let row = DatalibNode::builder().node(&node).words(text);
            out.push(self.part(row, section.at(text_at(Some(piece.start))))?);
        }
        if last.contains_key(&None) {
            let node = self.unplaced();
            let heading = vec![blocks::heading(2, UNPLACED)];
            let section = Section::says(Some(&node.uuid), heading).at(text_at(None));
            let row = DatalibNode::builder()
                .node(&node)
                .words(UNPLACED.to_string());
            out.push(self.part(row, section)?);
        }
        Ok(out)
    }

    /// The document's own node, which says the blocks `says`.
    fn own(
        &self,
        at: &Lineage,
        filings: Vec<FilingRow>,
        says: Range<usize>,
    ) -> anyhow::Result<NodeParts> {
        let of = |key: &str| str_at(&self.entry, key);
        let owner = self.entry.pointer("/owners/0");
        let author = owner.and_then(|o| str_at(o, "displayName"));
        // With no name it is no one a person would know.
        let address = owner.filter(|_| author.is_some());
        let address = address.and_then(|o| Handle::email(str_at(o, "emailAddress")?));
        let text = text_of(&self.body.blocks);
        let row = DatalibNode::builder()
            .node(&self.document.node.clone().under(at))
            .is_document(true)
            .item_count(Some(1))
            .created_at(of("createdTime").map(String::from))
            .modified_at(of("modifiedTime").map(String::from))
            .author(author.map(String::from))
            .author_handle(address.map(|h| h.as_str().to_string()))
            .words(format!("{}\n{text}", self.title))
            .source_url(self.url.clone());
        let head = Title {
            text: &self.title,
            suffix: None,
            document_uuid: Some(self.uuid()),
            source_url: self.url.as_deref(),
        };
        let mut on_page = vec![head.block()];
        on_page.extend(drawn(&self.body.blocks[says]));
        let section = Section::says(Some(self.uuid()), on_page);
        let front = Front::new()
            .name("name", &self.title)
            .plain("provider", Provider::GoogleDrive)
            .text("source_label", SOURCE_LABEL)
            .plain("document_uuid", self.uuid())
            .text("file_id", &self.file_id)
            .text_if("created_at", of("createdTime"))
            .text_if("modified_at", of("modifiedTime"))
            .text_if("source_url", self.url.as_deref());
        let mut node = self.part(row, section.at(OrderKey::default().number(0)))?;
        node.filings = filings;
        node.problems.extend(self.problems());
        node.document = Some(DocumentFacts {
            front,
            ..DocumentFacts::default()
        });
        Ok(node)
    }

    /// What of the file could not be shown.
    fn problems(&self) -> Vec<ProblemRow> {
        let body = &self.body;
        let mut found: Vec<(String, Problem)> = Vec::new();
        let on_file = |p: Problem| (self.uuid().to_string(), p);
        found.extend(
            unsupported::problems(&body.unsupported)
                .into_iter()
                .map(on_file),
        );
        found.extend(self.lost.clone().map(on_file));
        if let Some(first) = body.headings_unkeyed.first() {
            let n = body.headings_unkeyed.len();
            let (what, id) = match self.kind {
                Rendered::Deck => ("slide", "objectId"),
                Rendered::Doc | Rendered::Sheet => ("heading", "headingId"),
            };
            let why = format!("{n} {what}(s) have no {id}, so none of them is a row of its own");
            let p = Problem::explained(Reason::NoIdentity, Some(id.to_string()), &why);
            found.push(on_file(p.at(first.clone())));
        }
        for image in &body.images_missing {
            let mut p = Problem::field("image", Reason::BlobMissing, &image.name);
            p = p.at(image.pointer.clone());
            if let Some(id) = &image.id {
                p = p.about(id.clone());
            }
            let slide = image.slide.as_deref();
            let slide = slide.map(|s| ids::slide(&self.source_id, &self.file_id, s).uuid);
            found.push((slide.unwrap_or_else(|| self.uuid().to_string()), p));
        }
        let row = |(on, what): (String, Problem)| {
            let scope = Scope::Markdown(self.uuid());
            let (stage, severity) = (Stage::Render, Severity::Warning);
            ProblemRow::new(&self.source_id, stage, scope, Some(&on), severity, what)
        };
        found.into_iter().map(row).collect()
    }

    /// What the threads tied to no text are under.
    fn unplaced(&self) -> DataNodeRow {
        let id = ids::part(&self.source_id, &self.file_id, &["unplaced"]);
        let within = &self.document.inside;
        parts::named(id, &self.source_id, within, UNPLACED, "9 unplaced")
    }

    /// A thread's nodes, after the text it was made on: it is its first
    /// comment, and its replies sit in it.
    pub fn thread(&self, t: &Thread) -> anyhow::Result<Vec<NodeParts>> {
        let block = self.holding(t.quote.as_deref());
        let within = match block {
            Some(block) => self.headings.holding(block, &self.document).clone(),
            None => self.document.inside.below(&self.unplaced()),
        };
        let first = &t.messages[0];
        let name = t.quote.as_deref().and_then(first_line_name);
        let name = name.or_else(|| first_line_name(&first.text));
        let name = name.unwrap_or_else(|| "(empty thread)".to_string());
        let kind = self.kind.comment_kind();
        let id = &first.id;
        let node = DataNodeRow::new(&id.uuid, &self.source_id, kind)
            .named(name)
            .upstream(id.entity_kind, id.natural_key.clone(), None)
            .under(&within);
        let within = within.below(&node);
        let url = self.url.as_deref().map(|url| {
            let and = if url.contains('?') { "&" } else { "?" };
            format!("{url}{and}disco={}", t.comment_id)
        });
        let created = first.created.as_deref().unwrap_or_default();
        let at = threads_after(block).text(created).text(&t.comment_id);
        let messages = t.messages.iter().zip(comments::sections(t)).enumerate();
        let of_message = |(i, (m, section)): (usize, (&comments::Message, Section))| {
            let row = match i {
                0 => DatalibNode::builder().node(&node),
                _ => DatalibNode::builder()
                    .uuid(m.id.uuid.clone())
                    .kind(kind)
                    .upstream_id(Some(m.id.natural_key.clone()))
                    .upstream_entity_kind(Some(m.id.entity_kind.to_string()))
                    .lineage(&within),
            };
            let quote = t.quote.as_ref().filter(|_| i == 0);
            let words = quote.map_or_else(|| m.text.clone(), |q| format!("{q}\n{}", m.text));
            let row = row
                .item_count(Some(1))
                .created_at(m.created.clone())
                .modified_at(m.modified.clone())
                .author(Some(m.author.clone()))
                .author_handle(m.handle.as_ref().map(|h| h.as_str().to_string()))
                .words(words)
                .source_url(url.clone());
            self.part(row, section.at(at.clone().number(i as i64)))
        };
        messages.map(of_message).collect()
    }
}

/// A Doc's headings and a deck's slides, each keyed by the id Google keeps
/// through edits. One with no id is no node: its text is the part above's.
/// A Sheet's tabs are none.
fn headings(
    source_id: &str,
    file_id: &str,
    kind: Rendered,
    blocks: &[Block],
    file: &Document,
) -> HeadingNodes {
    let keyed = blocks.iter().enumerate().filter_map(|(at, b)| match b {
        Block::Heading {
            level,
            id: Some(id),
            ..
        } => Some((at, *level, b.text(), id)),
        _ => None,
    });
    match kind {
        Rendered::Sheet => HeadingNodes::new(HEADING, Vec::new(), source_id, file, |h| {
            unreachable!("a Sheet has no heading {h:?}")
        }),
        Rendered::Doc => {
            let outline = outline_of(keyed.map(|(at, level, text, _)| (at, level, text)));
            HeadingNodes::new(HEADING, outline, source_id, file, |h| {
                let Block::Heading { id: Some(id), .. } = &blocks[h.at] else {
                    unreachable!("the outline holds only headings with an id")
                };
                ids::heading(source_id, file_id, id)
            })
        }
        // Each directly in the deck, whatever it is called: `outline_of`
        // would leave out one titled "?".
        Rendered::Deck => {
            let slide = |(at, level, name, id): (usize, u8, String, &String)| Heading {
                at,
                level,
                name,
                key: id.clone(),
                nth: 1,
                parent: None,
            };
            let outline = keyed.map(slide).collect();
            HeadingNodes::new(kinds::SLIDE, outline, source_id, file, |h| {
                ids::slide(source_id, file_id, &h.key)
            })
        }
    }
}

/// What search reads of `blocks`, a line each.
fn text_of(blocks: &[Block]) -> String {
    let texts = blocks.iter().map(Block::text).filter(|t| !t.is_empty());
    texts.collect::<Vec<_>>().join("\n")
}
