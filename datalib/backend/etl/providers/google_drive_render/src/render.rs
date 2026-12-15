//! One document per Google Doc, Sheet or Slides deck: its newest capture as markdown,
//! each comment thread folded in after the text it was made on, and a
//! grid row for the file and for every comment and reply.

use std::collections::{BTreeMap, HashMap};
use std::ops::Range;

use datalib_blob_store::ref_address;
use datalib_etl_doc_common::outline::{outline_of, Heading, HeadingNodes};
use datalib_etl_doc_common::{markdown, Block};
use datalib_etl_google_drive::ingest::api::kind_of_mime;
use datalib_etl_google_drive::ingest::schema_raw::{image_pointer, CAPTURE_PARTS};
use datalib_etl_google_drive_config::FileKind;
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::Inputs;
use datalib_etl_render::kinds::HEADING;
use datalib_etl_render::section::{msg_class, Section, PAGE_PART};
use datalib_etl_render::title::{first_line_name, Title};
use datalib_handle::Handle;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::kinds::Kind;
use datalib_schema::node_filings::FilingRow;
use datalib_schema::problems::{Outcome, Problem, ProblemRow, Reason, Scope, Stage};
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::comments::{self, Thread};
use crate::ids;
use crate::kinds::SLIDE;
use crate::store::Capture;
use crate::tree::{self, Places};
use crate::unsupported;
use crate::{doc, sheet, slide};

/// v1: Docs only, with their comment threads.
/// v2: a Doc's images link the blob store rather than a copy beside it.
/// v3: the account's own comments mark its address as the account's, so
///     search reads it as `me`.
/// v4: the files that are not Docs are counted on record.
/// v5: a comment's time, which Drive stamps in its own UTC, says it
///     names no one's clock (`Z`).
/// v6: the files that are not Docs are a note, not a warning.
/// v7: a Doc sits under its folders, named, top first from My Drive or a
///     shared drive, and is filed under every other folder that holds it.
/// v8: every folder and drive a Doc is in is emitted once
///     (tree.rs, `Places::containers`).
/// v9: a comment thread's node is of the kind its first comment's row is,
///     `Google Doc Comment`.
/// v10: an image is linked by its key, held or not.
/// v11: a Doc carries no record of its commenters; its own row names the
///     account's address.
/// v12: the account is one card under the source's `People`, and a Doc's
///     row no longer names it.
/// v13: a comment thread with no quote is named for its first comment.
/// v14: a comment thread's first row is its node: named as the thread is;
///      no node names the account.
/// v15: a Doc's comments are numbered in the order the page shows them.
/// v16: kinds in Title Case (`Shared Drive`).
/// v17: Sheets render; a Doc's list is one block, and a comment thread on
///      one of its items follows that list rather than the next.
/// v18: Slides decks render.
/// v19: a Doc's heading is a row under the heading above it, its part of
///      the Doc a box under it, and a comment thread sits in the heading
///      whose part it was made on.
/// v20: an image the download kept no bytes of says so.
/// v21: a slide is a row in its deck, its part of the deck a box under
///      it, and each image not downloaded is a problem of its own.
pub const RENDER_VERSION: u32 = 21;

pub const SOURCE_LABEL: &str = "Google Drive";

/// Everything one Doc, Sheet or deck renders from.
pub struct FileInput<'a> {
    pub file_id: &'a str,
    pub entry: &'a Value,
    pub capture: &'a Capture,
    /// The native JSON, or why the store could not give it: the file
    /// still renders its title and comments, with the problem on it.
    pub native: Result<&'a Value, &'a Problem>,
    /// The step whose blob store holds the capture's images.
    pub blob_step: &'a str,
    pub comments: &'a [(String, Value)],
    /// Every folder and shared drive the store holds, and the folders
    /// each file is in as of the newest listing.
    pub places: &'a Places,
}

/// One Doc's, Sheet's or deck's document, as it goes in the store. `inputs` gets
/// every raw row it read.
pub fn render_file(
    source_id: &str,
    input: &FileInput<'_>,
    inputs: &Inputs,
) -> anyhow::Result<RenderedDocument> {
    let FileInput {
        file_id,
        entry,
        capture,
        native,
        blob_step,
        comments: comment_rows,
        places,
    } = *input;
    inputs.read("files", file_id);
    inputs.read("captures", &capture.id);
    inputs.read_all(
        "capture_parts",
        capture.parts.iter().map(|(id, _, _)| id.as_str()),
    );
    inputs.read_all("comments", comment_rows.iter().map(|(id, _)| id.as_str()));

    let image_paths: HashMap<String, String> = capture
        .parts
        .iter()
        .filter_map(|(_, part, bytes)| {
            bytes.as_ref()?;
            let pointer = image_pointer(part, file_id)?;
            let key = ref_address(blob_step, CAPTURE_PARTS, part);
            Some((pointer.to_string(), key))
        })
        .collect();

    let nothing = Value::Null;
    let file = FileFacts::of(source_id, file_id, entry, native.unwrap_or(&nothing))?;
    let mut body = match (native, file.kind) {
        (Ok(native), Rendered::Doc) => doc::convert(native, &image_paths),
        (Ok(native), Rendered::Sheet) => sheet::convert(native),
        (Ok(native), Rendered::Deck) => slide::convert(native, &image_paths),
        (Err(_), _) => doc::DocBody::default(),
    };
    if native.is_err() {
        body.blocks.push(Block::Raw {
            md: format!(
                "*The text of this {} is not in the mirror.*",
                file.kind.noun()
            ),
            text: String::new(),
        });
    }
    let threads = comments::threads(source_id, comment_rows, file.me.as_ref());
    let placed = comments::place(&threads, &body.blocks);

    let tree = file.tree(places, inputs);
    let headings = match file.kind {
        Rendered::Doc => doc_headings(source_id, file_id, &body.blocks, &tree.inside),
        Rendered::Deck => slides(source_id, file_id, &body.blocks, &tree.inside),
        Rendered::Sheet => doc_headings(source_id, file_id, &[], &tree.inside),
    };

    let front = file.front();
    let mut sections = vec![Section::unkeyed(file.head())];
    sections.extend(interleave(&body.blocks, &threads, &placed, &headings));

    let mut problems: Vec<ProblemRow> = Vec::new();
    let mut rows: Vec<DatalibNode> = Vec::new();
    rows.extend(file.row(&text_of(&body.blocks), &tree.file, &mut problems));
    for (node, part) in headings.parts(body.blocks.len()) {
        rows.extend(file.heading_row(node, &text_of(&body.blocks[part]), &mut problems));
    }
    let firsts = first_comment_indexes(&threads, &placed);
    for ((t, first), at) in threads.iter().zip(firsts).zip(&placed) {
        let in_part = match at {
            Some(at) => headings.holding(*at, &tree.inside),
            None => &tree.inside,
        };
        let thread = file.thread_node(t, in_part);
        rows.extend(comment_rows_of(
            &file,
            t,
            first,
            &thread,
            &tree.inside.below(&thread),
            &mut problems,
        ));
    }

    let problem_row = |item: Option<&str>, outcome, problem| {
        ProblemRow::new(
            source_id,
            Stage::Render,
            Scope::Markdown(&file.id.uuid),
            item,
            outcome,
            problem,
            Some(RENDER_VERSION),
        )
    };
    for p in unsupported::problems(&body.unsupported) {
        problems.push(problem_row(Some(&file.id.uuid), Outcome::Ok, p));
    }
    if let Err(p) = native {
        problems.push(problem_row(Some(&file.id.uuid), Outcome::Nulled, p.clone()));
    }
    if let Some(first) = body.headings_unkeyed.first() {
        let n = body.headings_unkeyed.len();
        let (what, id) = match file.kind {
            Rendered::Deck => ("slide", "objectId"),
            Rendered::Doc | Rendered::Sheet => ("heading", "headingId"),
        };
        let p = Problem::explained(
            Reason::NoIdentity,
            Some(id.to_string()),
            &format!("{n} {what}(s) have no {id}, so none of them is a row of its own"),
        )
        .at(first.clone());
        problems.push(problem_row(Some(&file.id.uuid), Outcome::Nulled, p));
    }
    for image in &body.images_missing {
        let mut p =
            Problem::field("image", Reason::BlobMissing, &image.name).at(image.pointer.clone());
        if let Some(id) = &image.id {
            p = p.about(id.clone());
        }
        let slide = image.slide.as_deref();
        let on = slide.map(|s| ids::slide(source_id, file_id, s).uuid);
        let on = on.as_deref().unwrap_or(&file.id.uuid);
        problems.push(problem_row(Some(on), Outcome::Nulled, p));
    }

    let doc = RenderedDocument {
        heading: None,
        text_hash_blake3: None,
        document_uuid: file.id.uuid.clone(),
        source_id: source_id.to_string(),
        render_unit_key: Some(file_id.to_string()),
        render_version: RENDER_VERSION,
        rows,
        front,
        sections,
        edges: Vec::new(),
        contact: None,
        filings: tree.filings,
        photos: Vec::new(),
        images: Vec::new(),
        problems,
    };
    Ok(doc)
}

/// Where each thread's first comment falls among the document's comments
/// in the order [`interleave`] lays them out: by the block each follows,
/// then those tied to no text.
fn first_comment_indexes(threads: &[Thread], placed: &[Option<usize>]) -> Vec<i64> {
    let mut in_page_order: Vec<usize> = (0..threads.len()).collect();
    in_page_order.sort_by_key(|&k| (placed[k].is_none(), placed[k]));
    let mut first = vec![0; threads.len()];
    let mut next = 0;
    for k in in_page_order {
        first[k] = next;
        next += threads[k].messages.len() as i64;
    }
    first
}

/// A Doc's headings as rows, each keyed by its id within the Doc. A
/// heading with no id is no row: its text is the part above's.
fn doc_headings(
    source_id: &str,
    file_id: &str,
    blocks: &[Block],
    in_file: &Lineage,
) -> HeadingNodes {
    let keyed = blocks.iter().enumerate().filter_map(|(at, b)| match b {
        Block::Heading {
            level, id: Some(_), ..
        } => Some((at, *level, b.text())),
        _ => None,
    });
    HeadingNodes::new(HEADING, outline_of(keyed), source_id, in_file, |h| {
        let Block::Heading { id: Some(id), .. } = &blocks[h.at] else {
            unreachable!("the outline holds only headings with an id")
        };
        ids::heading(source_id, file_id, id)
    })
}

/// A deck's slides as rows, each directly in the deck, whatever it is
/// called: [`outline_of`] would leave out one titled "?". A slide with no
/// `objectId` is no row: its text is the slide above's.
fn slides(source_id: &str, file_id: &str, blocks: &[Block], in_file: &Lineage) -> HeadingNodes {
    let outline = blocks.iter().enumerate().filter_map(|(at, b)| match b {
        Block::Heading {
            level,
            id: Some(id),
            ..
        } => Some(Heading {
            at,
            level: *level,
            name: b.text(),
            key: id.clone(),
            nth: 1,
            parent: None,
        }),
        _ => None,
    });
    HeadingNodes::new(SLIDE, outline.collect(), source_id, in_file, |h| {
        ids::slide(source_id, file_id, &h.key)
    })
}

/// What search reads of `blocks`, a line each.
fn text_of(blocks: &[Block]) -> String {
    blocks
        .iter()
        .map(Block::text)
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The body with each thread after the block it was made on; threads
/// placed nowhere go at the end, under a heading of their own. A
/// heading's part is boxed under its node, so a link to the heading
/// opens the Doc there, up to the next heading or the first thread in it.
fn interleave(
    blocks: &[Block],
    threads: &[Thread],
    placed: &[Option<usize>],
    headings: &HeadingNodes,
) -> Vec<Section> {
    let mut after: BTreeMap<usize, Vec<&Thread>> = BTreeMap::new();
    let mut unplaced: Vec<&Thread> = Vec::new();
    for (t, at) in threads.iter().zip(placed) {
        match at {
            Some(i) => after.entry(*i).or_default().push(t),
            None => unplaced.push(t),
        }
    }
    let class = msg_class(Provider::GoogleDrive, &[PAGE_PART]);
    let piece = |part: Range<usize>, tail: &str| match headings.starting_at(part.start) {
        Some(node) => Section::boxed(
            &node.uuid,
            class.clone(),
            &format!("{}\n", markdown(&blocks[part])),
        ),
        None => Section::unkeyed(format!("{}{tail}", markdown(&blocks[part]))),
    };
    let mut out = Vec::new();
    let mut pending: Vec<&Thread> = Vec::new();
    let mut start = 0;
    for i in 0..blocks.len() {
        if i > start && headings.starting_at(i).is_some() {
            out.push(piece(start..i, "\n\n"));
            start = i;
        }
        pending.extend(after.remove(&i).unwrap_or_default());
        if pending.is_empty() {
            continue;
        }
        out.push(piece(start..i + 1, "\n\n"));
        for t in pending.drain(..) {
            out.extend(comments::sections(t));
        }
        start = i + 1;
    }
    if start < blocks.len() {
        out.push(piece(start..blocks.len(), "\n"));
    }
    if !unplaced.is_empty() {
        out.push(Section::unkeyed(
            "\n## Comments not tied to the text\n\n".to_string(),
        ));
        for t in unplaced {
            out.extend(comments::sections(t));
        }
    }
    out
}

/// What a file that renders is: a Doc, a Sheet or a deck.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rendered {
    Doc,
    Sheet,
    Deck,
}

impl Rendered {
    pub fn of(kind: FileKind) -> Self {
        match kind {
            FileKind::Document => Rendered::Doc,
            FileKind::Spreadsheet => Rendered::Sheet,
            FileKind::Presentation => Rendered::Deck,
        }
    }

    /// `None` for a type of file Drive is not mirrored for.
    pub fn of_mime(mime: Option<&str>) -> Option<Self> {
        mime.and_then(kind_of_mime).map(Rendered::of)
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
            Rendered::Doc => crate::kinds::GOOGLE_DOC,
            Rendered::Sheet => crate::kinds::GOOGLE_SHEET,
            Rendered::Deck => crate::kinds::GOOGLE_SLIDES,
        }
    }

    fn comment_kind(self) -> Kind {
        match self {
            Rendered::Doc => crate::kinds::GOOGLE_DOC_COMMENT,
            Rendered::Sheet => crate::kinds::GOOGLE_SHEET_COMMENT,
            Rendered::Deck => crate::kinds::GOOGLE_SLIDES_COMMENT,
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

/// The node one file is, what it is filed under, and where its rows sit.
struct FileTree {
    /// The node the file's own row is.
    file: DataNodeRow,
    filings: Vec<FilingRow>,
    /// Inside the file: where a thread's first comment sits.
    inside: Lineage,
}

/// What the rows and the head of one file share.
struct FileFacts {
    source_id: String,
    kind: Rendered,
    file_id: String,
    id: datalib_id::Identity,
    title: String,
    url: Option<String>,
    created: Option<String>,
    modified: Option<String>,
    owner: Option<(String, Option<Handle>)>,
    /// The folders the file was in when it was captured, by id, as the
    /// download sorted them.
    parents: Vec<String>,
    /// The account, where this file names it: an owner, the last editor
    /// or whoever shared it, marked `me`.
    me: Option<Handle>,
}

impl FileFacts {
    fn of(source_id: &str, file_id: &str, entry: &Value, native: &Value) -> anyhow::Result<Self> {
        let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        let mime = entry.get("mimeType").and_then(Value::as_str);
        let Some(kind) = Rendered::of_mime(mime) else {
            anyhow::bail!("{file_id} is a {mime:?}, which does not render");
        };
        let me = crate::store::account_of(entry).map(|a| a.handle);
        let owner = entry.get("owners").and_then(|o| o.get(0)).and_then(|o| {
            let name = s(o, "displayName")?;
            let handle = o
                .get("emailAddress")
                .and_then(Value::as_str)
                .and_then(Handle::email);
            Some((name, handle))
        });
        Ok(Self {
            source_id: source_id.to_string(),
            kind,
            file_id: file_id.to_string(),
            id: ids::file(source_id, file_id),
            title: s(entry, "name")
                .or_else(|| {
                    native
                        .pointer(kind.title_pointer())
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "(untitled)".to_string()),
            url: s(entry, "webViewLink"),
            created: s(entry, "createdTime"),
            modified: s(entry, "modifiedTime"),
            owner,
            parents: tree::parents(entry),
            me,
        })
    }

    /// The file under its folders.
    fn tree(&self, places: &Places, inputs: &Inputs) -> FileTree {
        let md = &self.id.uuid;
        let parents = places.parents_of(&self.file_id, &self.parents, inputs);
        let (filings, at) = places.tree(&self.source_id, md, &parents, inputs);
        let file = DataNodeRow::new(md, &self.source_id, self.kind.kind())
            .named(Some(self.title.clone()))
            .upstream(self.id.entity_kind, self.id.natural_key.clone(), None)
            .under(&at);
        let inside = at.below(&file);
        FileTree {
            file,
            filings,
            inside,
        }
    }

    /// A heading's or a slide's row: its node, and the text of its part.
    fn heading_row(
        &self,
        node: &DataNodeRow,
        text: &str,
        problems: &mut Vec<ProblemRow>,
    ) -> Option<DatalibNode> {
        DatalibNode::builder()
            .node(node)
            .provider(Provider::GoogleDrive)
            .source_label(SOURCE_LABEL)
            .body(text.to_string())
            .document_uuid(Some(self.id.uuid.clone()))
            .build_or_record(&self.source_id, &self.file_id, RENDER_VERSION, problems)
    }

    /// A comment thread inside the file. It is its first comment, and its
    /// replies sit in it.
    fn thread_node(&self, t: &Thread, in_file: &Lineage) -> DataNodeRow {
        let first = &t.messages[0].id;
        DataNodeRow::new(&first.uuid, &self.source_id, self.kind.comment_kind())
            .named(
                t.quote
                    .as_deref()
                    .and_then(first_line_name)
                    .or_else(|| first_line_name(&t.messages[0].text))
                    .unwrap_or_else(|| "(empty thread)".to_string()),
            )
            .upstream(first.entity_kind, first.natural_key.clone(), None)
            .under(in_file)
    }

    fn front(&self) -> Front {
        Front::new()
            .name("name", &self.title)
            .plain("provider", Provider::GoogleDrive)
            .text("source_label", SOURCE_LABEL)
            .plain("document_uuid", &self.id.uuid)
            .text("file_id", &self.file_id)
            .text_if("created_at", self.created.as_deref())
            .text_if("modified_at", self.modified.as_deref())
            .text_if("source_url", self.url.as_deref())
    }

    fn head(&self) -> String {
        Title {
            text: &self.title,
            suffix: None,
            document_uuid: Some(&self.id.uuid),
            source_url: self.url.as_deref(),
        }
        .render()
    }

    fn row(
        &self,
        text: &str,
        node: &DataNodeRow,
        problems: &mut Vec<ProblemRow>,
    ) -> Option<DatalibNode> {
        let (author, handle) = match &self.owner {
            Some((name, handle)) => (
                Some(name.clone()),
                handle.as_ref().map(|h| h.as_str().to_string()),
            ),
            None => (None, None),
        };
        DatalibNode::builder()
            .node(node)
            .provider(Provider::GoogleDrive)
            .source_label(SOURCE_LABEL)
            .is_document(true)
            .item_count(Some(1))
            .created_at(self.created.clone())
            .modified_at(self.modified.clone())
            .author(author)
            .author_handle(handle)
            .body(format!("{}\n{text}", self.title))
            .source_url(self.url.clone())
            .document_uuid(Some(self.id.uuid.clone()))
            .build_or_record(&self.source_id, &self.file_id, RENDER_VERSION, problems)
    }
}

/// The rows of `t`'s comments: the first is the thread's node, the
/// replies sit in it.
fn comment_rows_of(
    file: &FileFacts,
    t: &Thread,
    first: i64,
    thread: &DataNodeRow,
    in_thread: &Lineage,
    problems: &mut Vec<ProblemRow>,
) -> Vec<DatalibNode> {
    let url = file.url.as_deref().map(|u| {
        format!(
            "{u}{}disco={}",
            if u.contains('?') { "&" } else { "?" },
            t.comment_id
        )
    });
    t.messages
        .iter()
        .enumerate()
        .filter_map(|(i, m)| {
            let mut body = m.text.clone();
            if let (0, Some(q)) = (i, &t.quote) {
                body = format!("{q}\n{body}");
            }
            let row = match i {
                0 => DatalibNode::builder().node(thread),
                _ => DatalibNode::builder()
                    .uuid(m.id.uuid.clone())
                    .kind(file.kind.comment_kind())
                    .upstream_id(Some(m.id.natural_key.clone()))
                    .upstream_entity_kind(Some(m.id.entity_kind.to_string()))
                    .lineage(in_thread),
            };
            row.provider(Provider::GoogleDrive)
                .source_label(SOURCE_LABEL)
                .item_count(Some(1))
                .created_at(m.created.clone())
                .modified_at(m.modified.clone())
                .author(Some(m.author.clone()))
                .author_handle(m.handle.as_ref().map(|h| h.as_str().to_string()))
                .message_index(Some(first + i as i64))
                .body(body)
                .source_url(url.clone())
                .document_uuid(Some(file.id.uuid.clone()))
                .build_or_record(&file.source_id, &t.key, RENDER_VERSION, problems)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_doc_common::Inline;
    use datalib_etl_render::section::join;
    use datalib_id::composite_key;
    use serde_json::json;

    fn para(text: &str) -> Block {
        Block::Para(vec![Inline::plain(text)])
    }

    fn heading(level: u8, text: &str) -> Block {
        Block::Heading {
            level,
            content: vec![Inline::plain(text)],
            id: Some(text.to_string()),
        }
    }

    fn no_headings() -> HeadingNodes {
        HeadingNodes::new(HEADING, Vec::new(), "src", &Lineage::top(), |_| {
            unreachable!("no heading to mint")
        })
    }

    fn headings_of(blocks: &[Block]) -> HeadingNodes {
        doc_headings("src", "f", blocks, &Lineage::top())
    }

    fn thread(source: &str, key: &str, quote: &str) -> Thread {
        comments::threads(
            source,
            &[(
                key.to_string(),
                json!({"author": {"displayName": "Data"}, "content": "Noted.",
                       "quotedFileContent": {"value": quote}}),
            )],
            None,
        )
        .remove(0)
    }

    /// A thread on a list item waits for the list to end, so the list is
    /// not cut in two.
    #[test]
    fn a_thread_on_a_list_item_follows_the_whole_list() {
        let b = vec![
            para("Away team:"),
            Block::List {
                ordered: false,
                items: vec![vec![para("Riker")], vec![para("Worf")]],
            },
            para("Energize."),
        ];
        let t = vec![thread("src", "f#1", "Riker")];
        let placed = comments::place(&t, &b);
        let md = join(&interleave(&b, &t, &placed, &no_headings()));
        let list = md.find("- Riker\n- Worf\n\n<details").expect(&md);
        assert!(md[list..].contains("</details>\n\nEnergize.\n"), "{md}");
    }

    /// The TNG Doc's three threads each numbered their first comment 0.
    #[test]
    fn comments_are_numbered_in_the_order_the_page_shows_them() {
        let b = vec![para("Captain's log."), para("Engage.")];
        let t = vec![
            thread("src", "f#1", "not in the text"),
            thread("src", "f#2", "Engage."),
            thread("src", "f#3", "Captain's log."),
        ];
        let placed = comments::place(&t, &b);
        assert_eq!(first_comment_indexes(&t, &placed), [2, 1, 0]);
        let md = join(&interleave(&b, &t, &placed, &no_headings()));
        let at = |k: usize| md.find(&t[k].messages[0].id.uuid).expect(&md);
        assert!(at(2) < at(1) && at(1) < at(0), "{md}");
    }

    #[test]
    fn a_thread_placed_nowhere_goes_at_the_end() {
        let b = vec![para("Captain's log.")];
        let t = vec![thread("src", "f#1", "not in the text")];
        let placed = comments::place(&t, &b);
        let md = join(&interleave(&b, &t, &placed, &no_headings()));
        assert!(
            md.starts_with("Captain's log.\n\n## Comments not tied to the text\n\n<details"),
            "{md}"
        );
    }

    /// A heading's row is known by its `headingId`, so renaming the
    /// heading keeps its row, and a link to it, where they were.
    #[test]
    fn a_renamed_heading_keeps_its_row() {
        let keyed = |text: &str| Block::Heading {
            level: 1,
            content: vec![Inline::plain(text)],
            id: Some(composite_key(&["t.0", "h.away"])),
        };
        let before = headings_of(&[keyed("Away team")]);
        let after = headings_of(&[keyed("Away team, revised")]);
        assert_eq!(before.nodes[0].uuid, after.nodes[0].uuid);
        assert_eq!(after.nodes[0].name.as_deref(), Some("Away team, revised"));
    }

    /// A heading's part of a Doc is boxed under its row, so a link to it
    /// opens the Doc there; a thread made in it ends the box.
    #[test]
    fn a_headings_part_is_boxed_under_its_row_up_to_the_next_heading() {
        let b = vec![
            para("Captain's log."),
            heading(1, "Away team"),
            para("Phaser on stun."),
            para("Beam down."),
            heading(2, "Bridge"),
            para("Engage."),
        ];
        let t = vec![thread("src", "f#1", "Phaser on stun.")];
        let placed = comments::place(&t, &b);
        let headings = headings_of(&b);
        let sections = interleave(&b, &t, &placed, &headings);
        let uuid = |name: &str| {
            let at = headings
                .outline
                .iter()
                .position(|h| h.name == name)
                .unwrap();
            Some(headings.nodes[at].uuid.clone())
        };
        let part = |name: &str| {
            let uuid = uuid(name);
            sections
                .iter()
                .find(|s| s.uuid == uuid)
                .map(|s| s.md.as_str())
        };
        assert_eq!(sections[0].md, "Captain's log.\n\n");
        assert_eq!(part("Away team"), Some("# Away team\n\nPhaser on stun.\n"));
        assert_eq!(part("Bridge"), Some("## Bridge\n\nEngage.\n"));
        let md = join(&sections);
        let thread = md.find("<details").expect(&md);
        assert!(md[thread..].contains("</details>\n\nBeam down."), "{md}");
        assert_eq!(
            headings.nodes[1].parent_uuid,
            uuid("Away team"),
            "Bridge sits under Away team"
        );
    }
}
