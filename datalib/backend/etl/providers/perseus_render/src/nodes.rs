//! The work, its editions and books, and a chapter's page and sections, each
//! made alone.

use anyhow::{Context, Result};
use jiff::{SignedDuration, Timestamp};

use datalib_etl_organize::NodeParts;
use datalib_etl_perseus::{WORK_SHORT, WORK_TITLE, WORK_URN};
use datalib_etl_render::blocks::{attrs, para, text as plain, Block, Inline};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::node_parts::DocumentFacts;
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::section::{msg_class, Section};
use datalib_id::{edge_id, Identity};
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::{DatalibNode, DatalibNodeBuilder};
use datalib_schema::edges::{EdgeKind, EdgeRow};
use datalib_schema::kinds::Kind;
use datalib_schema::providers::Provider;

use crate::render::align::{split, Group, Sentence};
use crate::tei::Edition;
use crate::{ids, kinds};

const SOURCE_LABEL: &str = "Perseus";
const AUTHOR: &str = "Thucydides";

/// The edition a book page links out to: the one Scaife opens by default.
const DEFAULT_EDITION: &str = "perseus-grc2";

/// A chapter of one edition, as its passages name it:
/// `<file>:<book>.<chapter>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chapter<'a> {
    pub edition: Edition<'a>,
    book: &'a str,
    chapter: &'a str,
}

/// `<file>:<book>.<chapter>.<section>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Passage<'a> {
    pub chapter: Chapter<'a>,
    section: &'a str,
}

impl<'a> Chapter<'a> {
    pub fn parse(key: &'a str) -> Result<Self> {
        let parsed = key.split_once(':').and_then(|(file, at)| {
            let (book, chapter) = at.split_once('.')?;
            Some(Chapter {
                edition: Edition::of_file(file)?,
                book,
                chapter,
            })
        });
        parsed.with_context(|| format!("{key} names no chapter"))
    }

    /// The key of the same chapter in another edition.
    pub fn in_edition(self, other: &str) -> String {
        format!("{}:{}.{}", Edition::file(other), self.book, self.chapter)
    }

    pub fn id(self, source_id: &str) -> Identity {
        ids::chapter(source_id, self.book, self.chapter, self.edition.id)
    }

    fn locator(self) -> String {
        format!("{}.{}", number(self.book), number(self.chapter))
    }

    fn node(self, source_id: &str) -> DataNodeRow {
        identified(self.id(source_id), source_id, kinds::CHAPTER)
            .under(&in_edition(source_id, self.edition))
    }
}

impl<'a> Passage<'a> {
    pub fn parse(key: &'a str) -> Result<Self> {
        let (chapter, section) = key.rsplit_once('.').context("a passage has a section")?;
        let chapter = Chapter::parse(chapter)?;
        Ok(Passage { chapter, section })
    }

    /// The key of the same passage in another edition.
    pub fn in_edition(self, other: &str) -> String {
        format!("{}.{}", self.chapter.in_edition(other), self.section)
    }

    fn sentence(self, source_id: &str, edition: &str, nth: usize) -> Identity {
        let Chapter { book, chapter, .. } = self.chapter;
        ids::sentence(source_id, book, chapter, self.section, edition, nth)
    }
}

/// How a passage's sentences go with those of the same one in `other`.
pub struct Beside<'a> {
    pub other: &'a str,
    /// The passage's own, and the other's.
    pub groups: Vec<Group>,
}

/// Where in its chapter the passage of `key` is.
pub fn section_of(key: &str) -> u32 {
    number(key.rsplit('.').next().unwrap_or_default())
}

/// As [`crate::tei::passages`] reads one, it is a number.
fn number(n: &str) -> u32 {
    n.parse().unwrap_or(0)
}

/// Nothing of the work has a date. It is given one a text sorted by its
/// date reads in order by.
fn stamp(book: &str, chapter: u32, section: u32) -> String {
    let base: Timestamp = "2026-01-01T00:00:00Z".parse().expect("a literal instant");
    let at = SignedDuration::from_secs(i64::from(number(book)) * 10_000 + i64::from(chapter));
    let at = at + SignedDuration::from_millis(i64::from(section));
    datalib_time::IsoOffsetTimestamp::utc(base + at).to_rfc3339()
}

fn scaife(passage: &str) -> String {
    format!("https://scaife.perseus.org/reader/{passage}/")
}

fn identified(id: Identity, source_id: &str, kind: Kind) -> DataNodeRow {
    DataNodeRow::new(id.uuid, source_id, kind).upstream(id.entity_kind, id.natural_key, None)
}

fn work_node(source_id: &str) -> DataNodeRow {
    identified(ids::work(source_id), source_id, kinds::WORK)
        .named(WORK_TITLE.to_string())
        .place()
}

fn in_work(source_id: &str) -> Lineage {
    Lineage::top().below(&work_node(source_id))
}

fn edition_node(source_id: &str, edition: Edition) -> DataNodeRow {
    identified(
        ids::edition(source_id, edition.id),
        source_id,
        kinds::EDITION,
    )
    .place()
    .under(&in_work(source_id))
}

fn in_edition(source_id: &str, edition: Edition) -> Lineage {
    in_work(source_id).below(&edition_node(source_id, edition))
}

fn part(
    node: &DataNodeRow,
    more: impl FnOnce(DatalibNodeBuilder) -> DatalibNodeBuilder,
) -> Result<NodeParts> {
    let row = DatalibNode::builder()
        .node(node)
        .provider(Provider::Perseus)
        .source_label(SOURCE_LABEL);
    let mut problems = Vec::new();
    let row = more(row).build_or_record(&node.source_id, &node.uuid, &mut problems);
    let mut row = row.with_context(|| format!("node {} makes no row", node.uuid))?;
    row.source_id = Some(node.source_id.clone());
    Ok(NodeParts {
        problems,
        ..NodeParts::of(row)
    })
}

/// A page of its own, which opens with its title.
fn document(
    node: &DataNodeRow,
    title: String,
    front: Front,
    more: impl FnOnce(DatalibNodeBuilder) -> DatalibNodeBuilder,
) -> Result<NodeParts> {
    let own = part(node, |row| {
        let row = row.document_uuid(node.uuid.clone());
        more(row)
            .is_document(true)
            .item_count(1)
            .author(Some(AUTHOR.to_string()))
    })?;
    let front = front.text("name", &title);
    let head = vec![Block::Heading(1, vec![plain(title)])];
    Ok(NodeParts {
        section: Some(Section::says(Some(&node.uuid), head).at(OrderKey::position(0))),
        document: Some(DocumentFacts {
            front,
            ..DocumentFacts::default()
        }),
        ..own
    })
}

fn front() -> Front {
    Front::new()
        .plain("provider", Provider::Perseus)
        .plain("work", WORK_TITLE)
}

pub fn work(source_id: &str) -> Result<NodeParts> {
    part(&work_node(source_id), |row| row)
}

pub fn edition(source_id: &str, edition: Edition, title: String) -> Result<NodeParts> {
    part(&edition_node(source_id, edition).named(title), |row| row)
}

/// A book's index, which is no edition's.
pub fn book(source_id: &str, book: &str) -> Result<NodeParts> {
    let title = format!("{WORK_SHORT} Book {}", number(book));
    let node = identified(ids::book(source_id, book), source_id, kinds::BOOK)
        .named(title.clone())
        .under(&in_work(source_id));
    let front = front().plain("work_urn", WORK_URN).text("book", book);
    document(&node, title.clone(), front, |row| {
        row.created_at(stamp(book, 0, 0))
            .words(title)
            .source_url(scaife(&format!("{WORK_URN}.{DEFAULT_EDITION}:{book}")))
    })
}

/// A chapter's page: its title, which its sections follow. `opens` is what
/// the first says, and `beside` the editions it is aligned with.
pub fn chapter(
    source_id: &str,
    at: Chapter,
    edition_title: &str,
    opens: &str,
    beside: &[&str],
) -> Result<NodeParts> {
    let locator = at.locator();
    let name = format!("{locator} {edition_title}");
    let node = at.node(source_id).named(name.clone());
    let title = format!("{WORK_SHORT} {locator} — {edition_title}");
    let front = front()
        .text("edition", at.edition.id)
        .text("book", at.book)
        .text("chapter", at.chapter)
        .text("language", at.edition.lang());
    let own = document(&node, title, front, |row| {
        row.created_at(stamp(at.book, number(at.chapter), 0))
            .words(format!("{name}\n{opens}"))
            .source_url(scaife(&format!("{WORK_URN}.{}:{locator}", at.edition.id)))
    })?;
    let edges = beside.iter().map(|other| {
        let there = ids::chapter(source_id, at.book, at.chapter, other).uuid;
        edge((&node.uuid, None), (&there, None), other)
    });
    Ok(NodeParts {
        edges: edges.collect(),
        ..own
    })
}

/// A section, in its chapter's page, and in an edition that is aligned each
/// of its sentences, with an edge to those it goes with.
pub fn section(
    source_id: &str,
    at: Passage,
    text: &str,
    beside: &[Beside],
) -> Result<Vec<NodeParts>> {
    let Passage { chapter, section } = at;
    let Chapter { edition, .. } = chapter;
    let id = ids::section(
        source_id,
        chapter.book,
        chapter.chapter,
        section,
        edition.id,
    );
    let chapter_node = chapter.node(source_id);
    let within = in_edition(source_id, edition).below(&chapter_node);
    let node = identified(id, source_id, kinds::SECTION).under(&within);
    let locator = format!("{}.{}", chapter.locator(), number(section));
    let piece = |node: &DataNodeRow, says: &str| {
        part(node, |row| {
            row.document_uuid(chapter_node.uuid.clone())
                .created_at(stamp(
                    chapter.book,
                    number(chapter.chapter),
                    number(section),
                ))
                .author(Some(AUTHOR.to_string()))
                .words(says.to_string())
                .source_url(scaife(&format!("{WORK_URN}.{}:{locator}", edition.id)))
        })
    };

    let sentences = match beside {
        [] => Vec::new(),
        _ => split::split_for(edition.lang(), text),
    };
    let sentence = |nth| at.sentence(source_id, edition.id, nth);
    let body = match beside {
        [] => para(text),
        _ => wrap_sentences(text, &sentences, |nth| sentence(nth).uuid),
    };
    let says = vec![Block::Heading(3, vec![plain(locator.clone())]), body];
    let class = msg_class(Provider::Perseus, &[]);
    let order = OrderKey::position(number(section) as usize + 1);
    let mut nodes = vec![NodeParts {
        section: Some(Section::in_box(&node.uuid, class, says).at(order)),
        ..piece(&node, text)?
    }];

    let in_section = within.below(&node);
    for (nth, says) in sentences.iter().enumerate() {
        let node = identified(sentence(nth), source_id, kinds::SENTENCE)
            .sort_key(format!("{nth:010}"))
            .under(&in_section);
        let edges = beside.iter().flat_map(|Beside { other, groups }| {
            let there = ids::chapter(source_id, chapter.book, chapter.chapter, other).uuid;
            let from = (chapter_node.uuid.as_str(), Some(node.uuid.as_str()));
            let theirs = groups.iter().filter(|(ours, _)| ours.contains(&nth));
            let theirs = theirs.flat_map(|(_, theirs)| theirs);
            let to = theirs.map(|nth| at.sentence(source_id, other, *nth).uuid);
            to.map(|to| edge(from, (&there, Some(&to)), "bilingual-alignment"))
                .collect::<Vec<_>>()
        });
        nodes.push(NodeParts {
            edges: edges.collect(),
            ..piece(&node, &says.text)?
        });
    }
    Ok(nodes)
}

/// From a document, or a place in it, to another.
fn edge(from: (&str, Option<&str>), to: (&str, Option<&str>), label: &str) -> EdgeRow {
    EdgeRow {
        kind: EdgeKind::Link.as_i64(),
        edge_uuid: edge_id(from.0, from.1, to.0, to.1, Some(label)),
        src_document_uuid: from.0.to_string(),
        src_anchor_uuid: from.1.map(str::to_string),
        dst_document_uuid: to.0.to_string(),
        dst_anchor_uuid: to.1.map(str::to_string),
        label: Some(label.to_string()),
    }
}

/// `text` with each sentence in a span of its own, which an edge to it
/// names.
fn wrap_sentences(
    text: &str,
    sentences: &[Sentence],
    anchor_for: impl Fn(usize) -> String,
) -> Block {
    let mut runs = Vec::new();
    let mut cursor = 0usize;
    for (i, sent) in sentences.iter().enumerate() {
        if sent.start > cursor {
            runs.push(plain(&text[cursor..sent.start]));
        }
        runs.push(Inline::Element {
            tag: "span".to_string(),
            attrs: attrs(&[("data-section-uuid", &anchor_for(i))]),
            text: vec![plain(&text[sent.start..sent.end])],
        });
        cursor = sent.end;
    }
    if cursor < text.len() {
        runs.push(plain(&text[cursor..]));
    }
    Block::Para(runs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_render::section::join;

    const FILE: &str = "tlg0003.tlg001.perseus-grc2.xml:1.2.3";

    fn md(text: &str, beside: &[Beside]) -> String {
        let made = section("perseus", Passage::parse(FILE).unwrap(), text, beside);
        join(made.unwrap()[0].section.as_slice())
    }

    #[test]
    fn a_passage_is_its_key() {
        let at = Passage::parse(FILE).unwrap();
        assert_eq!(at.in_edition("perseus-grc2"), FILE);
        assert_eq!(at.chapter.locator(), "1.2");
        assert_eq!(at.section, "3");
        assert!(Passage::parse("__cts__.xml:1.2.3").is_err());
    }

    /// A text sorted by its made-up dates reads in order.
    #[test]
    fn the_stamps_are_in_reading_order() {
        let stamps = [
            stamp("1", 0, 0),
            stamp("1", 2, 0),
            stamp("1", 2, 9),
            stamp("1", 10, 1),
            stamp("2", 0, 0),
        ];
        assert!(stamps.is_sorted(), "{stamps:?}");
    }

    /// The TEI decodes `&lt;` to `<`, and here it goes back to showing as
    /// one, with a span to each sentence and with none.
    #[test]
    fn a_text_is_text_and_its_sentences_have_anchors_where_it_is_aligned() {
        let text = "<b>x</b> & co. Next.";
        let whole = md(text, &[]);
        assert!(
            whole.contains("\n&lt;b&gt;x&lt;/b&gt; &amp; co. Next.\n"),
            "{whole}"
        );
        let beside = Beside {
            other: "1st1K-eng1",
            groups: Vec::new(),
        };
        let anchor = |nth| ids::sentence("perseus", "1", "2", "3", "perseus-grc2", nth).uuid;
        let spans = format!(
            "<span data-section-uuid=\"{}\">&lt;b&gt;x&lt;/b&gt; &amp; co.</span> \
             <span data-section-uuid=\"{}\">Next.</span>",
            anchor(0),
            anchor(1)
        );
        let aligned = md(text, &[beside]);
        assert!(aligned.contains(&spans), "{aligned}");
    }
}
