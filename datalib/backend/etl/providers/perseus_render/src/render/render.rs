//! Render one document per book plus one per (chapter, edition), each
//! emitting into the render store all rows for that doc.

use anyhow::{Context, Result};
use jiff::{SignedDuration, Timestamp};

use datalib_etl::progress::Progress;
use datalib_etl_render::blocks::{attrs, para, text as plain, Block, Inline};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::node_parts::NodeParts;
use datalib_etl_render::section::Section as DocSection;
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::edges::EdgeRow;
use datalib_schema::problems::ProblemRow;
use datalib_schema::providers::Provider;

use super::align::{split, PerseusAlignments, Sentence};
use super::parse::{Book, Chapter, Edition, ParsedPerseus, Section};
use super::tree;
use crate::ids;
use datalib_etl_perseus::{WORK_SHORT, WORK_TITLE, WORK_URN};
use datalib_id::{edge_id, Identity};

/// The edition a book page links out to: the one Scaife opens by default.
const DEFAULT_EDITION_URN: &str = "urn:cts:greekLit:tlg0003.tlg001.perseus-grc2";

/// Synthetic `created_at` base. Drives the grid's global sort so default
/// ordering yields reading order (Book 1 Chapter 1 first).
fn ts_base() -> Timestamp {
    "2026-01-01T00:00:00Z".parse().expect("a literal instant")
}

fn render_synth_ts(ts: Timestamp) -> String {
    datalib_time::IsoOffsetTimestamp::utc(ts).to_rfc3339()
}

#[derive(Debug, Default, Clone)]
pub struct RenderSummary {
    pub documents_total: usize,
    pub documents_rendered: usize,
    pub rows_emitted: usize,
}

/// The work and its editions.
pub fn containers(parsed: &ParsedPerseus, source_id: &str) -> Result<Vec<NodeParts>> {
    tree::containers(source_id, &parsed.editions)
        .iter()
        .map(|node| NodeParts::place(node, Provider::Perseus, "Perseus"))
        .collect()
}

pub fn render_all(
    parsed: &ParsedPerseus,
    alignments: &PerseusAlignments,
    source_id: &str,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<RenderSummary> {
    let mut summary = RenderSummary::default();

    // One book doc each, plus one doc per (chapter, edition) the
    // edition actually covers.
    let total: usize = parsed
        .books
        .iter()
        .map(|b| {
            1 + b
                .chapters
                .iter()
                .map(|c| {
                    parsed
                        .editions
                        .iter()
                        .filter(|e| chapter_covers(c, &e.id))
                        .count()
                })
                .sum::<usize>()
        })
        .sum();
    summary.documents_total = total;
    progress.set_length(Some(total as u64));

    for book in &parsed.books {
        render_book(book, source_id, &mut summary, on_doc_complete)?;
        progress.inc(1);

        for chapter in &book.chapters {
            for edition in &parsed.editions {
                if !chapter_covers(chapter, &edition.id) {
                    continue;
                }
                render_chapter(
                    book,
                    chapter,
                    edition,
                    alignments,
                    source_id,
                    &mut summary,
                    on_doc_complete,
                )?;
                progress.inc(1);
            }
        }
    }
    Ok(summary)
}

fn chapter_covers(chapter: &Chapter, edition_id: &str) -> bool {
    chapter
        .sections
        .iter()
        .any(|s| !s.text(edition_id).is_empty())
}

fn render_book(
    book: &Book,
    source_id: &str,
    summary: &mut RenderSummary,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<()> {
    let m_uuid = ids::book(source_id, &book.n).uuid;
    let (front, says) = render_book_says(book);

    let mut problems: Vec<ProblemRow> = Vec::new();
    let mut rows: Vec<DatalibNode> = book_datalib_node(source_id, book, &m_uuid, &mut problems)
        .into_iter()
        .collect();
    let chain = tree::book(source_id, &book.n, &book_title(&book.n));
    tree::place(&mut rows, &chain);
    let edges: Vec<EdgeRow> = Vec::new();

    summary.rows_emitted += rows.len();
    on_doc_complete(RenderedDocument {
        heading: None,
        document_uuid: m_uuid.clone(),
        source_id: source_id.to_string(),
        rows,
        front,
        sections: vec![DocSection::says(Some(&m_uuid), says)],
        edges,
        contact: None,
        filings: Vec::new(),
        photos: Vec::new(),
        track: Vec::new(),
        images: Vec::new(),
        problems,
    })
    .with_context(|| format!("on_doc_complete book {}", book.n))?;

    summary.documents_rendered += 1;
    Ok(())
}

fn render_chapter(
    book: &Book,
    chapter: &Chapter,
    edition: &Edition,
    alignments: &PerseusAlignments,
    source_id: &str,
    summary: &mut RenderSummary,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<()> {
    let m_uuid = ids::chapter(source_id, &book.n, &chapter.n, &edition.id).uuid;
    let (front, sections) = render_chapter_sections(source_id, chapter, edition, alignments);

    let mut problems: Vec<ProblemRow> = Vec::new();
    let mut rows: Vec<DatalibNode> = Vec::with_capacity(1 + chapter.sections.len());
    rows.extend(chapter_datalib_node(
        book,
        chapter,
        edition,
        &m_uuid,
        source_id,
        &mut problems,
    ));
    let mut idx = 0i64;
    for sec in &chapter.sections {
        let text = sec.text(&edition.id);
        if text.is_empty() {
            continue;
        }
        let s_uuid = ids::section(source_id, &book.n, &chapter.n, &sec.n, &edition.id).uuid;
        rows.extend(section_datalib_node(
            book,
            chapter,
            sec,
            edition,
            &s_uuid,
            &m_uuid,
            text,
            idx,
            source_id,
            &mut problems,
        ));
        idx += 1;
    }
    let chain = tree::chapter(
        source_id,
        edition,
        ids::chapter(source_id, &book.n, &chapter.n, &edition.id),
        &conversation_name(&book.n, &chapter.n, edition),
    );
    tree::place(&mut rows, &chain);
    if alignments.is_aligned(&edition.id) {
        for sec in &chapter.sections {
            let uuid = ids::section(source_id, &book.n, &chapter.n, &sec.n, &edition.id).uuid;
            let Some(within) = rows.iter().find(|r| r.uuid == uuid).cloned() else {
                continue;
            };
            let id = |nth| ids::sentence(source_id, &book.n, &chapter.n, &sec.n, &edition.id, nth);
            let sentences = split::split_for(&edition.lang, sec.text(&edition.id));
            rows.extend(sentence_nodes(
                &within,
                &sentences,
                id,
                source_id,
                &mut problems,
            ));
        }
    }
    let edges = chapter_edges(source_id, book, chapter, edition, &m_uuid, alignments);

    summary.rows_emitted += rows.len();
    on_doc_complete(RenderedDocument {
        heading: None,
        document_uuid: m_uuid.clone(),
        source_id: source_id.to_string(),
        rows,
        front,
        sections,
        edges,
        contact: None,
        filings: Vec::new(),
        photos: Vec::new(),
        track: Vec::new(),
        images: Vec::new(),
        problems,
    })
    .with_context(|| {
        format!(
            "on_doc_complete chapter {}.{} ({})",
            book.n, chapter.n, edition.id
        )
    })?;

    summary.documents_rendered += 1;
    Ok(())
}

fn chapter_locator(book_n: &str, ch_n: &str) -> String {
    let bn: u32 = book_n.parse().unwrap_or(0);
    let ci: u32 = ch_n.parse().unwrap_or(0);
    format!("{bn}.{ci}")
}

fn conversation_name(book_n: &str, ch_n: &str, edition: &Edition) -> String {
    format!("{} {}", chapter_locator(book_n, ch_n), edition.title)
}

fn book_title(book_n: &str) -> String {
    let bn: u32 = book_n.parse().unwrap_or(0);
    format!("{WORK_SHORT} Book {bn}")
}

fn render_book_says(book: &Book) -> (Front, Vec<Block>) {
    let title = book_title(&book.n);
    let front = Front::new()
        .plain("provider", "perseus")
        .plain("work", WORK_TITLE)
        .plain("work_urn", WORK_URN)
        .text("book", &book.n)
        .text("name", &title);
    (front, vec![Block::Heading(1, vec![plain(title)])])
}

/// A chapter's front matter, and its sections: the head, then one per
/// section of the text.
fn render_chapter_sections(
    source_id: &str,
    chapter: &Chapter,
    edition: &Edition,
    alignments: &PerseusAlignments,
) -> (Front, Vec<DocSection>) {
    let locator = chapter_locator(&chapter.book_n, &chapter.n);
    let title = format!("{WORK_SHORT} {locator} — {}", edition.title);
    let front = Front::new()
        .plain("provider", "perseus")
        .plain("work", WORK_TITLE)
        .text("edition", &edition.id)
        .text("book", &chapter.book_n)
        .text("chapter", &chapter.n)
        .text("name", &title)
        .text("language", &edition.lang);
    let head = Block::Heading(1, vec![plain(title)]);
    let chapter_uuid = ids::chapter(source_id, &chapter.book_n, &chapter.n, &edition.id).uuid;
    let mut sections = vec![DocSection::says(Some(&chapter_uuid), vec![head])];
    let aligned = alignments.is_aligned(&edition.id);
    for sec in &chapter.sections {
        let text = sec.text(&edition.id);
        if text.is_empty() {
            continue;
        }
        let s_uuid = ids::section(source_id, &chapter.book_n, &chapter.n, &sec.n, &edition.id).uuid;
        let body = if aligned {
            let sentences = split::split_for(&edition.lang, text);
            wrap_sentences(text, &sentences, |i| {
                ids::sentence(
                    source_id,
                    &chapter.book_n,
                    &chapter.n,
                    &sec.n,
                    &edition.id,
                    i,
                )
                .uuid
            })
        } else {
            para(text)
        };
        let at = format!("{}.{}.{}", chapter.book_n, chapter.n, sec.n);
        sections.push(DocSection::in_box(
            &s_uuid,
            "msg msg--perseus".to_string(),
            vec![Block::Heading(3, vec![plain(at)]), body],
        ));
    }
    (front, sections)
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

fn chapter_text_for_grid(chapter: &Chapter, edition: &Edition) -> String {
    let mut out = conversation_name(&chapter.book_n, &chapter.n, edition);
    for sec in &chapter.sections {
        let text = sec.text(&edition.id);
        if text.is_empty() {
            continue;
        }
        out.push('\n');
        out.push_str(&format!(
            "[{}.{}.{}] {text}",
            chapter.book_n, chapter.n, sec.n
        ));
    }
    out
}

fn book_text_for_grid(book: &Book) -> String {
    book_title(&book.n)
}

fn synth_stamp(book_n: &str, ch_n: i64) -> String {
    let bi: i64 = book_n.parse().unwrap_or(0);
    let offset = bi * 10_000 + ch_n;
    render_synth_ts(ts_base() + SignedDuration::from_secs(offset))
}

/// `None`, with the reason recorded on `problems`, when the row will
/// not validate — see `DatalibNodeBuilder::build_or_record`.
fn book_datalib_node(
    stanza: &str,
    book: &Book,
    bk_uuid: &str,
    problems: &mut Vec<ProblemRow>,
) -> Option<DatalibNode> {
    DatalibNode::builder()
        .uuid(bk_uuid.to_string())
        .provider(Provider::Perseus)
        .kind(crate::kinds::BOOK)
        .source_label("Perseus")
        .is_document(true)
        .item_count(Some(1))
        .created_at(Some(synth_stamp(&book.n, 0)))
        .author(Some("Thucydides".to_string()))
        .name(Some(book_title(&book.n)))
        .words(book_text_for_grid(book))
        .source_url(Some(format!(
            "https://scaife.perseus.org/reader/{DEFAULT_EDITION_URN}:{}/",
            book.n
        )))
        .upstream_id(Some(ids::book(stanza, &book.n).natural_key))
        .upstream_entity_kind(Some(ids::KIND_BOOK.to_string()))
        .document_uuid(Some(bk_uuid.to_string()))
        .build_or_record(stanza, bk_uuid, problems)
}

/// `None`, with the reason recorded on `problems`, when the row will
/// not validate — see `DatalibNodeBuilder::build_or_record`.
#[allow(clippy::too_many_arguments)]
fn chapter_datalib_node(
    book: &Book,
    chapter: &Chapter,
    edition: &Edition,
    ch_uuid: &str,
    stanza: &str,
    problems: &mut Vec<ProblemRow>,
) -> Option<DatalibNode> {
    let ci: i64 = chapter.n.parse().unwrap_or(0);
    let bi: u32 = book.n.parse().unwrap_or(0);
    let ci_u: u32 = ci as u32;
    DatalibNode::builder()
        .uuid(ch_uuid.to_string())
        .provider(Provider::Perseus)
        .kind(crate::kinds::CHAPTER)
        .source_label("Perseus")
        .is_document(true)
        .item_count(Some(1))
        .created_at(Some(synth_stamp(&book.n, ci)))
        .author(Some("Thucydides".to_string()))
        .name(Some(conversation_name(&book.n, &chapter.n, edition)))
        .words(chapter_text_for_grid(chapter, edition))
        .source_url(Some(format!(
            "https://scaife.perseus.org/reader/{WORK_URN}.{}:{bi}.{ci_u}/",
            edition.id
        )))
        .upstream_id(Some(
            ids::chapter(stanza, &book.n, &chapter.n, &edition.id).natural_key,
        ))
        .upstream_entity_kind(Some(ids::KIND_CHAPTER.to_string()))
        .document_uuid(Some(ch_uuid.to_string()))
        .build_or_record(stanza, ch_uuid, problems)
}

#[allow(clippy::too_many_arguments)]
/// `None`, with the reason recorded on `problems`, when the row will
/// not validate — see `DatalibNodeBuilder::build_or_record`.
fn section_datalib_node(
    book: &Book,
    chapter: &Chapter,
    sec: &Section,
    edition: &Edition,
    sec_uuid: &str,
    ch_uuid: &str,
    text: &str,
    idx: i64,
    stanza: &str,
    problems: &mut Vec<ProblemRow>,
) -> Option<DatalibNode> {
    let bi: u32 = book.n.parse().unwrap_or(0);
    let ci: u32 = chapter.n.parse().unwrap_or(0);
    let si: u32 = sec.n.parse().unwrap_or(0);
    let created_at = {
        let ci_i64: i64 = ci as i64;
        let chapter_secs = bi as i64 * 10_000 + ci_i64;
        let ts = ts_base()
            + SignedDuration::from_secs(chapter_secs)
            + SignedDuration::from_millis(idx + 1);
        render_synth_ts(ts)
    };
    DatalibNode::builder()
        .uuid(sec_uuid.to_string())
        .provider(Provider::Perseus)
        .kind(crate::kinds::SECTION)
        .source_label("Perseus")
        .created_at(Some(created_at))
        .author(Some("Thucydides".to_string()))
        .words(text.to_string())
        .source_url(Some(format!(
            "https://scaife.perseus.org/reader/{WORK_URN}.{}:{bi}.{ci}.{si}/",
            edition.id
        )))
        .upstream_id(Some(
            ids::section(stanza, &book.n, &chapter.n, &sec.n, &edition.id).natural_key,
        ))
        .upstream_entity_kind(Some(ids::KIND_SECTION.to_string()))
        .document_uuid(Some(ch_uuid.to_string()))
        .build_or_record(stanza, ch_uuid, problems)
}

/// The sentences of the section `within`, each a node, since that is what a
/// link starts at.
fn sentence_nodes(
    within: &DatalibNode,
    sentences: &[Sentence],
    id: impl Fn(usize) -> Identity,
    stanza: &str,
    problems: &mut Vec<ProblemRow>,
) -> Vec<DatalibNode> {
    let chapter = within.document_uuid.as_deref().unwrap_or_default();
    let node = |(nth, sentence): (usize, &Sentence)| {
        let id = id(nth);
        let row = DatalibNode::builder()
            .uuid(id.uuid)
            .provider(Provider::Perseus)
            .kind(crate::kinds::SENTENCE)
            .source_label("Perseus")
            .created_at(within.created_at.clone())
            .author(within.author.clone())
            .words(sentence.text.clone())
            .source_url(within.source_url.clone())
            .upstream_id(Some(id.natural_key))
            .upstream_entity_kind(Some(id.entity_kind.to_string()))
            .document_uuid(Some(chapter.to_string()))
            .build_or_record(stanza, chapter, problems)?;
        Some(DatalibNode {
            parent_uuid: Some(within.uuid.clone()),
            place_uuid: within.place_uuid.clone(),
            sort_key: format!("{nth:010}"),
            ..row
        })
    };
    sentences.iter().enumerate().filter_map(node).collect()
}

/// Edges from this edition's chapter doc to its configured alignment
/// counterparts: one doc-level edge per counterpart edition (label =
/// counterpart short id) plus one `bilingual-alignment` edge per
/// aligned sentence pair. Empty unless `edition` is in an
/// `alignment_pairs` entry.
fn chapter_edges(
    source_id: &str,
    book: &Book,
    chapter: &Chapter,
    edition: &Edition,
    m_uuid: &str,
    alignments: &PerseusAlignments,
) -> Vec<EdgeRow> {
    let mut edges: Vec<EdgeRow> = Vec::new();
    let mut doc_level_seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let bilingual = Some("bilingual-alignment");

    for sec in &chapter.sections {
        for pa in alignments.for_section(&book.n, &chapter.n, &sec.n) {
            // Orient the pair so `this` is `edition`: `this_is_a` picks
            // which side of each group's index lists belongs to us.
            let (other_id, this_is_a) = if pa.a_id == edition.id {
                (pa.b_id.as_str(), true)
            } else if pa.b_id == edition.id {
                (pa.a_id.as_str(), false)
            } else {
                continue;
            };
            let other_md = ids::chapter(source_id, &book.n, &chapter.n, other_id).uuid;

            // One doc-level edge per counterpart, label = its short id.
            if doc_level_seen.insert(other_id.to_string()) {
                let label = Some(other_id);
                edges.push(EdgeRow {
                    kind: datalib_schema::edges::EdgeKind::Link.as_i64(),
                    edge_uuid: edge_id(m_uuid, None, &other_md, None, label),
                    src_document_uuid: m_uuid.to_string(),
                    src_anchor_uuid: None,
                    dst_document_uuid: other_md.clone(),
                    dst_anchor_uuid: None,
                    label: label.map(str::to_string),
                });
            }

            for g in &pa.groups {
                let (this_idxs, other_idxs) = if this_is_a {
                    (&g.a, &g.b)
                } else {
                    (&g.b, &g.a)
                };
                for &si in this_idxs {
                    let src_anchor =
                        ids::sentence(source_id, &book.n, &chapter.n, &sec.n, &edition.id, si).uuid;
                    for &di in other_idxs {
                        let dst_anchor =
                            ids::sentence(source_id, &book.n, &chapter.n, &sec.n, other_id, di)
                                .uuid;
                        edges.push(EdgeRow {
                            kind: datalib_schema::edges::EdgeKind::Link.as_i64(),
                            edge_uuid: edge_id(
                                m_uuid,
                                Some(&src_anchor),
                                &other_md,
                                Some(&dst_anchor),
                                bilingual,
                            ),
                            src_document_uuid: m_uuid.to_string(),
                            src_anchor_uuid: Some(src_anchor.clone()),
                            dst_document_uuid: other_md.clone(),
                            dst_anchor_uuid: Some(dst_anchor),
                            label: bilingual.map(str::to_string),
                        });
                    }
                }
            }
        }
    }
    edges
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::align::align_all;
    use crate::render::parse::{Book, Chapter, Edition, Section};
    use datalib_etl_render::section::join;
    use std::collections::BTreeMap;

    fn render_chapter_md(
        source_id: &str,
        chapter: &Chapter,
        edition: &Edition,
        alignments: &PerseusAlignments,
    ) -> String {
        join(&render_chapter_sections(source_id, chapter, edition, alignments).1)
    }

    fn edition(id: &str, lang: &str, title: &str) -> Edition {
        Edition {
            id: id.to_string(),
            short: id.rsplit('-').next().unwrap_or(id).to_string(),
            lang: lang.to_string(),
            title: title.to_string(),
        }
    }

    fn section(n: &str, texts: &[(&str, &str)]) -> Section {
        Section {
            n: n.to_string(),
            texts: texts
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<BTreeMap<_, _>>(),
        }
    }

    /// A chapter is read together inside its edition, which is a place
    /// inside the work; its sections sit in the chapter. A book's index
    /// sits in the work, which no edition owns.
    #[test]
    fn a_chapter_sits_in_its_edition_in_the_work() {
        let ed = edition("perseus-grc2", "grc", "Ἱστορίαι — Jones");
        let book = Book {
            n: "1".into(),
            chapters: vec![Chapter {
                book_n: "1".into(),
                n: "1".into(),
                sections: vec![section("1", &[("perseus-grc2", "Θουκυδίδης ξυνέγραψε.")])],
            }],
        };
        let parsed = ParsedPerseus {
            books: vec![book],
            editions: vec![ed],
            ..ParsedPerseus::default()
        };
        let mut docs = Vec::new();
        render_all(
            &parsed,
            &PerseusAlignments::default(),
            "perseus",
            &Progress::noop(),
            &mut |d| {
                docs.push(d);
                Ok(())
            },
        )
        .unwrap();
        let work = ids::work("perseus").uuid;
        let edition = ids::edition("perseus", "perseus-grc2").uuid;
        let chapter = ids::chapter("perseus", "1", "1", "perseus-grc2").uuid;
        let section = ids::section("perseus", "1", "1", "1", "perseus-grc2").uuid;
        let book_doc = &docs[0];
        assert_eq!(book_doc.rows[0].parent_uuid.as_deref(), Some(work.as_str()));
        let places = containers(&parsed, "perseus").unwrap();
        let places: Vec<_> = places
            .iter()
            .map(|n| (n.uuid(), n.row.parent_uuid.as_deref(), n.row.is_place))
            .collect();
        assert_eq!(
            places,
            [
                (work.as_str(), None, true),
                (edition.as_str(), Some(work.as_str()), true)
            ],
            "the work and its edition, each once"
        );
        let ch = &docs[1];
        let own = ch.own_node().unwrap();
        assert_eq!(
            (own.uuid.as_str(), own.parent_uuid.as_deref(), own.is_place),
            (chapter.as_str(), Some(edition.as_str()), false)
        );
        let row = |uuid: &str| ch.rows.iter().find(|r| r.uuid == uuid).unwrap();
        assert_eq!(row(&chapter).parent_uuid.as_deref(), Some(edition.as_str()));
        assert_eq!(row(&section).parent_uuid.as_deref(), Some(chapter.as_str()));
        assert_eq!(
            row(&section).document_uuid.as_deref(),
            Some(chapter.as_str())
        );
        assert_eq!(row(&section).place_uuid.as_deref(), Some(edition.as_str()));
    }

    #[test]
    fn chapter_md_carries_edition_title_and_section_anchor() {
        let ed = edition("perseus-grc2", "grc", "Ἱστορίαι — Jones");
        let chapter = Chapter {
            book_n: "1".into(),
            n: "1".into(),
            sections: vec![section("1", &[("perseus-grc2", "Θουκυδίδης ξυνέγραψε.")])],
        };
        let md = render_chapter_md("perseus", &chapter, &ed, &PerseusAlignments::default());
        assert!(md.contains("# Thucydides 1.1 — Ἱστορίαι — Jones"));
        let s_uuid = ids::section("perseus", "1", "1", "1", "perseus-grc2").uuid;
        assert!(md.contains(&format!("data-section-uuid=\"{s_uuid}\"")));
        // No per-sentence spans when the edition isn't in a pair.
        assert!(!md.contains("<span data-section-uuid"));
    }

    /// An edition's title and its text are text: the TEI decodes `&lt;`
    /// to `<`, and here it goes back to showing as one, sentence spans
    /// and all.
    #[test]
    fn a_chapter_in_markup_renders_escaped() {
        let ed = edition("perseus-grc2", "grc", "<script>x</script> & co");
        let chapter = Chapter {
            book_n: "1".into(),
            n: "1".into(),
            sections: vec![section("1", &[("perseus-grc2", "<b>x</b> & co.")])],
        };
        let md = render_chapter_md("perseus", &chapter, &ed, &PerseusAlignments::default());
        let body = md.as_str();
        assert!(
            !body.contains("<script>") && !body.contains("<b>"),
            "{body}"
        );
        assert!(
            body.contains("# Thucydides 1.1 — &lt;script&gt;x&lt;/script&gt; &amp; co\n"),
            "{body}"
        );
        assert!(
            body.contains("\n&lt;b&gt;x&lt;/b&gt; &amp; co.\n"),
            "{body}"
        );

        let text = "<b>x</b> & co. Next.";
        let sentence = |start: usize, end: usize| Sentence {
            text: text[start..end].to_string(),
            start,
            end,
        };
        let sentences = [sentence(0, 14), sentence(15, 20)];
        assert_eq!(
            datalib_etl_render::blocks::draw(&[wrap_sentences(text, &sentences, |i| format!(
                "s{i}"
            ))])
            .trim_end(),
            "<span data-section-uuid=\"s0\">&lt;b&gt;x&lt;/b&gt; &amp; co.</span> \
             <span data-section-uuid=\"s1\">Next.</span>"
        );
    }

    #[test]
    fn unaligned_edition_emits_no_edges() {
        let ed = edition("1st1K-eng1", "eng", "History — Smith");
        let book = Book {
            n: "1".into(),
            chapters: vec![],
        };
        let chapter = Chapter {
            book_n: "1".into(),
            n: "1".into(),
            sections: vec![section("1", &[("1st1K-eng1", "First. Second.")])],
        };
        let edges = chapter_edges(
            "perseus",
            &book,
            &chapter,
            &ed,
            &ids::chapter("perseus", "1", "1", "1st1K-eng1").uuid,
            &PerseusAlignments::default(),
        );
        assert!(edges.is_empty());
    }

    #[test]
    fn conversation_name_has_locator_prefix() {
        let ed = edition(
            "perseus-eng6",
            "eng",
            "History of the Peloponnesian War — Crawley",
        );
        assert_eq!(
            conversation_name("6", "98", &ed),
            "6.98 History of the Peloponnesian War — Crawley"
        );
    }

    /// A link starts at a node, so an aligned edition's sentences are nodes
    /// of the section they are in, and the store takes the chapter.
    #[test]
    fn a_link_between_two_editions_starts_at_a_sentence() {
        let (grc, eng) = ("perseus-grc2", "1st1K-eng1");
        let both = [(grc, "Θουκυδίδης ξυνέγραψε."), (eng, "Thucydides wrote.")];
        let parsed = ParsedPerseus {
            books: vec![Book {
                n: "1".into(),
                chapters: vec![Chapter {
                    book_n: "1".into(),
                    n: "1".into(),
                    sections: vec![section("1", &both)],
                }],
            }],
            editions: vec![edition(grc, "grc", "Greek"), edition(eng, "eng", "English")],
            ..ParsedPerseus::default()
        };
        let pair = [(grc.to_string(), eng.to_string())];
        // One sentence a side, so no model is loaded.
        let runtime = tokio::runtime::Builder::new_current_thread().build();
        let alignments = runtime.unwrap().block_on(align_all(&parsed, &pair));
        let alignments = alignments.unwrap();
        let mut nodes = Vec::new();
        render_all(
            &parsed,
            &alignments,
            "perseus",
            &Progress::noop(),
            &mut |d| {
                for part in d.into_parts()? {
                    nodes.push(part.checked()?);
                }
                Ok(())
            },
        )
        .unwrap();

        let sentence = |e| ids::sentence("perseus", "1", "1", "1", e, 0).uuid;
        for (own, other) in [(grc, eng), (eng, grc)] {
            let node = nodes.iter().find(|n| n.uuid() == sentence(own));
            let node: &NodeParts = node.expect("the sentence is a node");
            let section = ids::section("perseus", "1", "1", "1", own).uuid;
            assert_eq!(node.row.parent_uuid, Some(section));
            let to: Vec<_> = node
                .edges
                .iter()
                .map(|e| e.dst_anchor_uuid.clone())
                .collect();
            assert_eq!(to, [Some(sentence(other))]);
        }
    }
}
