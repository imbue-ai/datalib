//! One note as nodes: the document, and each of its headings.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result};
use datalib_etl_doc_common::in_place::deleted_notice;
use datalib_etl_doc_common::outline::{outline_of, Document, HeadingNodes};
use datalib_etl_organize::NodeParts;
use datalib_etl_render::blocks::{self, markdown, words, Block};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::kinds::HEADING;
use datalib_etl_render::node_parts::DocumentFacts;
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::section::{msg_class, Section, PAGE_PART};
use datalib_etl_render::title::Title;
use datalib_id::{IdNamespace, Identity};
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::datalib_nodes::{DatalibNode, DatalibNodeBuilder};
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_schema::providers::Provider;
use datalib_schema::row_images::RowImage;
use datalib_uri::file_link;

use crate::headings::{self, HeadingKey, NoteKey};
use crate::ids::NoteIds;
use crate::links::rewrite;
use crate::markers::{self, Markers};
use crate::vault::{self, Vault};

const PROVIDER: Provider = Provider::Markdown;
pub const SOURCE_LABEL: &str = "Markdown";

/// The `entity_kind` of a note's id. Unlike [`crate::kinds::NOTE`], which is the
/// grid's label and may be reworded, this is part of the uuid.
pub const ENTITY_KIND_NOTE: &str = "note";
const ENTITY_KIND_NOTE_ID: &str = "note_id";
const ENTITY_KIND_FOLDER: &str = "folder";

/// A note is its path under the scan root, or the `id:` it gives itself,
/// so the id carries no stamp: an edit moves the file's mtime, and must
/// not move the note's id.
pub fn note_id(source_id: &str, note: NoteKey<'_>) -> Identity {
    let (kind, key) = match note {
        NoteKey::Path(path) => (ENTITY_KIND_NOTE, path),
        NoteKey::Id(id) => (ENTITY_KIND_NOTE_ID, id),
    };
    Identity::mint(
        IdNamespace::Markdown,
        source_id,
        None,
        kind,
        key.to_string(),
        None,
    )
}

/// A folder under the scan root, by its path there (`Bridge/Ops`).
pub fn folder_id(source_id: &str, rel_path: &str) -> Identity {
    Identity::mint(
        IdNamespace::Markdown,
        source_id,
        None,
        ENTITY_KIND_FOLDER,
        rel_path.to_string(),
        None,
    )
}

/// The name a person knows a note by: its file name without `.md`, the
/// way Obsidian titles it.
pub fn title_of(rel_path: &str) -> String {
    let name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let lower = name.to_ascii_lowercase();
    [".markdown", ".md"]
        .iter()
        .find(|ext| lower.ends_with(*ext) && name.len() > ext.len())
        .map_or(name, |ext| &name[..name.len() - ext.len()])
        .to_string()
}

/// A note split into the YAML properties block it opens with, if it opens
/// with one (`---` on the first line, closed by `---` or `...`), and the
/// rest. A note whose block never closes is all body, as an editor reads
/// it.
pub fn split_properties(text: &str) -> (Option<&str>, &str) {
    let is_marker = |line: &str, marks: &[&str]| marks.contains(&line.trim_end());
    let Some(first_end) = text.find('\n') else {
        return (None, text);
    };
    if !is_marker(&text[..first_end], &["---"]) {
        return (None, text);
    }
    let mut at = first_end + 1;
    while at <= text.len() {
        let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
        if is_marker(&text[at..end], &["---", "..."]) {
            let properties = text[first_end + 1..at].trim_end_matches(['\n', '\r']);
            let body = text.get(end + 1..).unwrap_or("");
            return (Some(properties), body);
        }
        at = end + 1;
    }
    (None, text)
}

/// What a top-level key of a note's properties says: the first line
/// `key: value` with no indent and a value, the value unquoted. Nothing
/// else of the block is read as YAML.
pub fn property<'p>(properties: &'p str, key: &str) -> Option<&'p str> {
    properties.lines().find_map(|line| {
        let value = line.strip_prefix(key)?.strip_prefix(':')?.trim();
        let value = ['"', '\'']
            .iter()
            .find_map(|q| value.strip_prefix(*q)?.strip_suffix(*q))
            .unwrap_or(value);
        (!value.is_empty()).then_some(value)
    })
}

/// The properties that may say when a note was created, the first with a
/// value counting: `created` (Obsidian's templates) means it; `date`
/// (Jekyll, Hugo) usually does; `published` is no earlier.
const CREATED_KEYS: [&str; 3] = ["created", "date", "published"];

/// When a note's properties say it was created, as a row stores a stamp
/// ([`markers::stamp`]), whatever the file's mtime says: that is the
/// copy's. `Err` names the key and what it says when that is no date.
fn created_in(properties: &str) -> Result<Option<String>, Box<Problem>> {
    let Some((key, written)) = CREATED_KEYS
        .iter()
        .find_map(|key| Some((*key, property(properties, key)?)))
    else {
        return Ok(None);
    };
    let stamp = markers::stamp(written);
    if datalib_time::validate_iso_offset(&stamp).is_err() {
        return Err(Box::new(Problem::field(
            key,
            Reason::CoercionFailed,
            written,
        )));
    }
    Ok(Some(stamp))
}

/// A note as the store holds it.
pub struct Note<'a> {
    /// Under the source's root.
    pub path: &'a str,
    pub text: &'a str,
    pub modified_at: Option<&'a str>,
    /// When a sync first found its file gone.
    pub deleted_at: Option<&'a str>,
    /// The folder the config names.
    pub root: Option<&'a Path>,
}

impl Note<'_> {
    /// The note and each of its headings. `ids` is what the note gives, and
    /// `vault` what its links name.
    pub fn nodes(&self, ids: &NoteIds, vault: &Vault) -> Result<Vec<NodeParts>> {
        let source_id = vault.source_id.as_str();
        let row = vault::note(self.path, ids);
        let key = vault.key_of(&row);
        let own = note_id(source_id, key);
        let (properties, body) = split_properties(self.text);
        let title = title_of(self.path);
        let at = datalib_etl_render::folders::of_file(self.path, &|p| folder_id(source_id, p));
        let node = DataNodeRow::new(&own.uuid, source_id, crate::kinds::NOTE)
            .named(title.clone())
            .upstream(own.entity_kind, own.natural_key, None);
        let mut drawing = Drawing {
            source_id,
            uuid: own.uuid,
            document: Document::new(node, &at),
            problems: Vec::new(),
            deleted_at: self.deleted_at,
        };
        let is_there = self.deleted_at.is_none();
        if let (true, Some(given), NoteKey::Path(_)) = (is_there, &ids.note, key) {
            let holder = vault.holder(given).unwrap_or_default();
            let why =
                format!("the id `{given}` is also `{holder}`'s; this note is known by its path");
            drawing.found(None, repeated_id(&why));
        }
        let created = match properties.map_or(Ok(None), created_in) {
            Ok(created) => created,
            Err(problem) => {
                drawing.found(None, *problem);
                None
            }
        };

        let head = Title {
            text: &title,
            suffix: None,
            document_uuid: Some(&drawing.uuid),
            // The file's link names where the folder is now; in the page's
            // text, moving the folder would change every page.
            source_url: None,
        };
        let mut says = vec![head.block()];
        says.extend(self.deleted_at.map(deleted_notice));
        says.extend(blocks::code("yaml", properties.unwrap_or("")));
        let above_the_text = says.len();
        let mut images = BTreeSet::new();
        let pieces = headings::cut(body.trim_end());
        let headings = drawing.headings(&pieces, key, ids);
        let mut parts = Vec::new();
        let mut whole = Vec::new();
        let mut opens = true;
        for (i, (heading, text)) in pieces.iter().enumerate() {
            if text.trim().is_empty() {
                continue;
            }
            let marked = heading.as_ref().map(|_| markers::read(under(text)));
            let marked = marked.unwrap_or_default();
            // A title the note opens with is on the page already.
            let is_title = heading
                .as_ref()
                .is_some_and(|h| opens && h.level == 1 && h.key == headings::key(&title));
            opens = false;
            let drawn = drawn(text, heading.as_ref(), is_title, &marked, |target| {
                let link = vault.link(target, &row)?;
                images.extend(link.image.clone().flatten());
                Some(link)
            });
            // Only what is above the first heading is in none.
            match headings.starting_at(i) {
                None => says.extend(drawn),
                Some(heading) => {
                    whole.extend(drawn.iter().cloned());
                    let order = OrderKey::position(i + 1);
                    parts.extend(drawing.heading(heading, marked, drawn, order));
                }
            }
        }
        let front = Front::new()
            .name("name", &title)
            .plain("provider", PROVIDER)
            .text("source_label", SOURCE_LABEL)
            .plain("document_uuid", &drawing.uuid)
            .text("source_path", self.path)
            .text_if("created_at", created.as_deref())
            .text_if("modified_at", self.modified_at)
            .text_if("deleted_upstream_at", self.deleted_at);
        let text = says[above_the_text..].iter().cloned().chain(whole);
        let text: Vec<Block> = text.collect();
        let root = self.root.filter(|_| is_there);
        let link = root.and_then(|root| file_link(&root.join(self.path)));
        let node = drawing.document.node.clone();
        let row = drawing.row(&node, |row| {
            row.is_document(true)
                .item_count(1)
                .created_at(created.clone())
                .modified_at(self.modified_at.map(str::to_string))
                .touched_at(created)
                .words(words(&text).text)
                .source_url(link)
        });
        let image = |blake3| RowImage {
            row_uuid: drawing.uuid.clone(),
            blake3,
            blob_step: vault.files_in.clone(),
            part_of: None,
        };
        let own = NodeParts {
            section: Some(Section::says(Some(&drawing.uuid), says).at(OrderKey::position(0))),
            images: images.into_iter().map(image).collect(),
            document: Some(DocumentFacts {
                front,
                ..DocumentFacts::default()
            }),
            problems: drawing.problems,
            ..NodeParts::of(row.context("a note makes no row")?)
        };
        Ok(std::iter::once(own).chain(parts).collect())
    }
}

/// The lines under a heading's.
fn under(piece: &str) -> &str {
    piece.split_once('\n').map_or("", |(_, under)| under)
}

/// What a piece of a note says. Its `date::` line is drawn as a date chip
/// and its heading without its id; a heading that is the note's title is
/// not drawn. Each piece is drawn alone, so nothing its markup leaves open
/// reaches past it.
fn drawn(
    piece: &str,
    heading: Option<&headings::Heading>,
    is_title: bool,
    marked: &Markers,
    mut links: impl FnMut(&str) -> Option<vault::Link>,
) -> Vec<Block> {
    let under = under(piece);
    let line = &piece[..piece.len() - under.len()];
    let line = match (heading, headings::written(line), headings::title(line)) {
        _ if is_title => String::new(),
        (Some(h), Some(written), Some(name)) if written != name => {
            format!("{} {name}\n", "#".repeat(h.level))
        }
        _ => line.to_string(),
    };
    let (before, date, after) = markers::around_date(under, marked);
    let mut draw = |text: &str| markdown(&rewrite(text.trim_end(), &mut links));
    let mut says = draw(&format!("{line}{before}"));
    says.extend(date.map(|date| Block::Para(vec![date])));
    says.extend(draw(after));
    says
}

/// The note its nodes are made for, and what was found wrong with it.
struct Drawing<'a> {
    source_id: &'a str,
    uuid: String,
    document: Document,
    problems: Vec<ProblemRow>,
    deleted_at: Option<&'a str>,
}

impl Drawing<'_> {
    /// Something wrong with the note, or with the `heading` of it.
    fn found(&mut self, heading: Option<&str>, what: Problem) {
        let about = heading.unwrap_or(&self.uuid);
        self.problems.push(ProblemRow::new(
            self.source_id,
            Stage::Render,
            Scope::Markdown(&self.uuid),
            Some(about),
            Severity::Warning,
            what,
        ));
    }

    fn row(
        &mut self,
        node: &DataNodeRow,
        more: impl FnOnce(DatalibNodeBuilder) -> DatalibNodeBuilder,
    ) -> Option<DatalibNode> {
        let row = DatalibNode::builder()
            .node(node)
            .provider(PROVIDER)
            .source_label(SOURCE_LABEL)
            .deleted_upstream_at_utc(self.deleted_at.map(str::to_string))
            .document_uuid(self.uuid.clone());
        let row = more(row).build_or_record(self.source_id, &self.uuid, &mut self.problems)?;
        Some(DatalibNode {
            source_id: Some(self.source_id.to_string()),
            ..row
        })
    }

    /// The node of each heading, in the note, under the nearest above it of a
    /// higher level; its uuid is its section's ([`headings::section_id`]), so
    /// a link to it opens the note there.
    fn headings(
        &mut self,
        pieces: &[(Option<headings::Heading>, &str)],
        note: NoteKey<'_>,
        ids: &NoteIds,
    ) -> HeadingNodes {
        let written = pieces
            .iter()
            .enumerate()
            .filter_map(|(i, (heading, text))| {
                let level = u8::try_from(heading.as_ref()?.level).ok()?;
                Some((i, level, headings::title(text)?.to_string()))
            });
        let outline = outline_of(written);
        let nodes = HeadingNodes::new(HEADING, outline, self.source_id, &self.document, |h| {
            let text = HeadingKey::Text {
                key: &h.key,
                nth: h.nth,
            };
            let given = ids.at(h.at).and_then(|h| h.id.as_deref());
            headings::section_id(self.source_id, note, given.map_or(text, HeadingKey::Id))
        });
        for repeated in &ids.repeated {
            let why = format!(
                "the id `{}` is also the heading `{}`'s, above; this heading is known by its text",
                repeated.id, repeated.first
            );
            if let Some(node) = nodes.starting_at(repeated.at) {
                self.found(Some(&node.uuid), repeated_id(&why));
            }
        }
        nodes
    }

    fn heading(
        &mut self,
        node: &DataNodeRow,
        marked: Markers,
        says: Vec<Block>,
        order: OrderKey,
    ) -> Option<NodeParts> {
        let place = match marked.place {
            Some(Ok(place)) => Some(place),
            Some(Err(written)) => {
                let what = Problem::field("location", Reason::CoercionFailed, &written);
                self.found(Some(&node.uuid), what);
                None
            }
            None => None,
        };
        let row = self.row(node, |row| {
            row.created_at(marked.date)
                .geo(place)
                .words(words(&says).text)
        })?;
        let class = msg_class(PROVIDER, &[PAGE_PART]);
        Some(NodeParts {
            section: Some(Section::in_box(&node.uuid, class, says).at(order)),
            ..NodeParts::of(row)
        })
    }
}

/// An id is not used because something else has it, so what gives it is
/// known by its path or its text.
fn repeated_id(why: &str) -> Problem {
    Problem::explained(Reason::Ignored, Some("id".to_string()), why)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::of_note;
    use crate::vault::tests::vault;
    use datalib_etl_render::grid_index::RenderedDocument;
    use datalib_etl_render::section::join;

    const MODIFIED: &str = "2364-04-13T15:45:00Z";

    /// The note at `path` as its nodes make it, among `others`.
    fn among(path: &str, text: &str, others: &Vault, root: Option<&Path>) -> RenderedDocument {
        let note = Note {
            path,
            text,
            modified_at: Some(MODIFIED),
            deleted_at: None,
            root,
        };
        let parts = note.nodes(&of_note(text), others).unwrap();
        for part in &parts {
            part.clone().checked().unwrap();
        }
        let uuid = parts[0].uuid().to_string();
        RenderedDocument::of_parts(&uuid, parts).unwrap()
    }

    fn alone(path: &str, text: &str) -> RenderedDocument {
        among(path, text, &vault(&[(path, text)], &[]), None)
    }

    #[test]
    fn a_title_is_the_file_name_without_its_extension() {
        assert_eq!(title_of("Bridge/Warp core.md"), "Warp core");
        assert_eq!(title_of("Roster.MARKDOWN"), "Roster");
        assert_eq!(title_of("log.md.md"), "log.md");
        assert_eq!(title_of(".md"), ".md");
    }

    #[test]
    fn properties_are_split_off_only_when_their_block_closes() {
        let (p, body) = split_properties("---\ntags: [log]\n---\n# Log\n");
        assert_eq!((p, body), (Some("tags: [log]"), "# Log\n"));
        let (p, body) = split_properties("---\r\na: 1\r\n...\r\nbody");
        assert_eq!((p, body), (Some("a: 1"), "body"));
        assert_eq!(
            split_properties("---\nno close\n"),
            (None, "---\nno close\n")
        );
        assert_eq!(split_properties("# Log\n---\n"), (None, "# Log\n---\n"));
        assert_eq!(split_properties("---\n---"), (Some(""), ""));
    }

    /// The note's path is in the front matter as `source_path`, which is
    /// what makes search say where a note is filed.
    #[test]
    fn the_path_is_a_fact_and_the_properties_are_shown_as_written() {
        let md = among(
            "Bridge/Warp core.md",
            "---\ntags: [engineering]\n---\nAntimatter at 98%.\n",
            &vault(&[], &[]),
            Some(Path::new("/vault")),
        );
        let path = md.front.facts().iter().find(|f| f.key == "source_path");
        assert!(path.is_some(), "{:?}", md.front);
        let page = md.markdown();
        assert!(
            page.contains("source_path: \"Bridge/Warp core.md\""),
            "{page}"
        );
        assert!(page.contains("```yaml\ntags: [engineering]\n```"), "{page}");
        assert!(page.ends_with("Antimatter at 98%.\n\n"), "{page}");
        assert!(!page.contains("file://"), "{page}");
        assert_eq!(md.rows.len(), 1);
        assert_eq!(md.sections.len(), 1, "{:?}", md.sections);
        assert_eq!(md.sections[0].uuid.as_ref(), Some(&md.document_uuid));
        let row = &md.rows[0];
        assert_eq!(row.preview, "Antimatter at 98%.");
        assert!(row.is_document);
        assert_eq!(row.uuid, md.document_uuid);
        assert_eq!(
            row.source_url.as_deref(),
            Some("file:///vault/Bridge/Warp%20core.md")
        );
        let in_library = among(
            "Bridge/Warp core.md",
            "Antimatter at 98%.\n",
            &vault(&[], &[]),
            Some(Path::new("inputs/vault")),
        );
        assert_eq!(
            in_library.rows[0].source_url.as_deref(),
            Some("datalib:file/inputs/vault/Bridge/Warp%20core.md")
        );
    }

    #[test]
    fn a_note_sits_in_its_folder() {
        let data = alone("Crew/Away team/Data.md", "x");
        let folder = Some(folder_id("notes", "Crew/Away team").uuid);
        assert_eq!(data.rows[0].parent_uuid, folder);
        assert_eq!(data.rows[0].place_uuid, folder);
        assert_eq!(alone("Captain's log.md", "x").rows[0].parent_uuid, None);
    }

    #[test]
    fn a_note_is_its_path_whatever_it_says() {
        let uuid = |path, text| alone(path, text).document_uuid;
        assert_eq!(uuid("log.md", "one"), uuid("log.md", "two"));
        assert_ne!(uuid("log.md", "one"), uuid("Log.md", "one"));
    }

    /// A note carries each image its links name, once, under its own row,
    /// by the BLAKE3 its bytes are kept under; an image whose bytes are
    /// not held, and a note it links to, are not carried.
    #[test]
    fn a_note_carries_the_images_it_names() {
        let images = [
            ("Attachments/spot.png", Some("5907")),
            ("Attachments/lost.png", None),
        ];
        let vault = vault(&[("Crew/Data/Spot.md", "")], &images);
        let log = among("Captain's log.md",
                "![[spot.png]]\n\n## Away team\n\n![Spot](Attachments/spot.png) ![[lost.png]] [[Spot]]\n", &vault, None);
        assert_eq!(
            log.images,
            [RowImage {
                row_uuid: log.document_uuid.clone(),
                blake3: "5907".to_string(),
                blob_step: "notes/ingest".to_string(),
                part_of: None,
            }]
        );
        assert_eq!(log.rows[0].uuid, log.document_uuid);
    }

    /// A link to a heading must name a section the page it names has:
    /// the link and the page mint the section's uuid apart.
    #[test]
    fn a_link_to_a_heading_names_a_section_its_page_has() {
        let vault = vault(
            &[("Bridge/Warp core.md", ""), ("Captain's log.md", "")],
            &[],
        );
        let core = among("Bridge/Warp core.md",
                "Holding at 98%.\n\n## Diagnostics\n\n```text\n# matrix: aligned\n```\n\n## Diagnostics\n\nAgain.\n", &vault, None);
        // The first is the note's own.
        let keyed: Vec<&str> = core.sections[1..]
            .iter()
            .filter_map(|s| s.uuid.as_deref())
            .collect();
        assert_eq!(
            keyed.len(),
            2,
            "one section per heading, none in code: {keyed:?}"
        );
        assert_ne!(keyed[0], keyed[1]);
        let page = join(&core.sections);
        assert!(page.starts_with(&join(&core.sections[..1])));
        assert!(page.contains("Holding at 98%.\n\n<div id=\"m-"), "{page}");

        let log = among(
            "Captain's log.md",
            "See [[Warp core#Diagnostics]].",
            &vault,
            None,
        );
        let link = join(&log.sections);
        let target = format!("datalib:node/{}", keyed[0]);
        assert!(link.contains(&format!("(<{target}>)")), "{link}");
    }

    /// A heading is a row in its note, named for its text, so the uuid a
    /// link to it names is a node; text before the first heading is none.
    #[test]
    fn each_heading_is_a_row_in_its_note() {
        let vault = vault(&[("Bridge/Warp core.md", "")], &[]);
        let core = among(
            "Bridge/Warp core.md",
            "Holding at 98%.\n\n## Diagnostics\n\nAligned.\n\n# Repairs ##\n\nNone.\n",
            &vault,
            None,
        );
        let keyed: Vec<&str> = core.sections[1..]
            .iter()
            .filter_map(|s| s.uuid.as_deref())
            .collect();
        let headings: Vec<_> = core.rows[1..]
            .iter()
            .filter(|r| r.kind == "Heading")
            .map(|r| {
                (
                    r.uuid.as_str(),
                    r.kind.as_str(),
                    r.name.as_deref(),
                    r.parent_uuid.as_deref(),
                    r.document_uuid.as_deref(),
                    r.is_document,
                )
            })
            .collect();
        let doc = Some(core.document_uuid.as_str());
        assert_eq!(
            headings,
            vec![
                (keyed[0], "Heading", Some("Diagnostics"), doc, doc, false),
                (keyed[1], "Heading", Some("Repairs"), doc, doc, false),
            ]
        );
        assert!(core.problems.is_empty(), "{:?}", core.problems);
    }

    /// A heading sits under the nearest heading above it of a higher
    /// level, so `node:` on a chapter keeps its scenes.
    #[test]
    fn a_heading_sits_under_the_heading_above_it() {
        let log = alone(
            "Log.md",
            "Before.\n# Volume\n## Chapter 1\nOne.\n### 1.2 Later\nLater.\n\
                 #### 1.2.1 Detail\n## Chapter 2\nTwo.\n# Appendix\n### Loose\n",
        );
        let tree: Vec<_> = log.rows[1..]
            .iter()
            .filter(|r| r.kind == "Heading")
            .map(|r| {
                let parent = log
                    .rows
                    .iter()
                    .find(|p| Some(&p.uuid) == r.parent_uuid.as_ref())
                    .and_then(|p| p.name.as_deref());
                assert!(r.is_place, "the tree lists it: {r:?}");
                (r.name.as_deref(), parent, r.document_uuid.as_deref())
            })
            .collect();
        let doc = Some(log.document_uuid.as_str());
        assert_eq!(
            tree,
            vec![
                (Some("Volume"), Some("Log"), doc),
                (Some("Chapter 1"), Some("Volume"), doc),
                (Some("1.2 Later"), Some("Chapter 1"), doc),
                (Some("1.2.1 Detail"), Some("1.2 Later"), doc),
                (Some("Chapter 2"), Some("Volume"), doc),
                (Some("Appendix"), Some("Log"), doc),
                (Some("Loose"), Some("Appendix"), doc),
            ]
        );
        assert!(log.problems.is_empty(), "{:?}", log.problems);
    }

    /// The `date::` and `[place](geo:…)` lines under a heading date and
    /// place its row, and it sorts by that date, not by when its file was
    /// last written.
    #[test]
    fn the_lines_under_a_heading_date_and_place_it() {
        let log = alone(
            "Log.md",
            "## Stardate 41153.7\ndate:: 2364-04-13T15:45\n\
                 [Farpoint](geo:-12.5,130.8)\n\nArrived.\n\n\
                 ## Before\n\ndate:: 2364-04-12T09:00+01:00\n\nEarlier.\n\n\
                 ## Undated\n\nNo date here.\ndate:: 2364-05-01\n",
        );
        let rows: Vec<_> = log
            .rows
            .iter()
            .map(|r| {
                (
                    r.name.as_deref(),
                    r.created_at.as_deref(),
                    r.touched_at.as_deref(),
                    r.h3.is_some(),
                )
            })
            .collect();
        let file = Some("2364-04-13T15:45:00Z");
        assert_eq!(
            rows,
            vec![
                (Some("Log"), None, file, false),
                (
                    Some("Stardate 41153.7"),
                    Some("2364-04-13T15:45:00Z"),
                    Some("2364-04-13T15:45:00Z"),
                    true
                ),
                (
                    Some("Before"),
                    Some("2364-04-12T09:00:00+01:00"),
                    Some("2364-04-12T09:00:00+01:00"),
                    false
                ),
                (Some("Undated"), None, None, false),
            ]
        );
        assert_eq!(
            log.rows[1].h3,
            DatalibNode::builder()
                .node(&DataNodeRow::new("u", "notes", crate::kinds::HEADING))
                .provider(PROVIDER)
                .source_label(SOURCE_LABEL)
                .geo((-12.5, 130.8))
                .build()
                .unwrap()
                .h3
        );
        assert!(log.problems.is_empty(), "{:?}", log.problems);
        let page = join(&log.sections);
        assert!(
            page.contains("<time datetime=\"2364-04-13T15:45:00Z\""),
            "{page}"
        );
        assert!(!page.contains("date:: 2364-04-13"), "{page}");
        assert!(page.contains("date:: 2364-05-01"), "{page}");
    }

    /// A note that opens with a `#` heading saying its title again draws
    /// the title once, and the tree lists the note's other headings
    /// directly in it.
    #[test]
    fn a_heading_that_repeats_the_title_is_not_drawn_again() {
        let drawn = |path: &str, text: &str| {
            let doc = alone(path, text);
            (join(&doc.sections), doc)
        };
        let (page, log) = drawn("Log.md", "\n# Log\n\n## Later\nText.\n");
        assert!(!page.contains("# Log"), "{page}");
        assert!(page.contains("## Later"), "{page}");
        assert_eq!(log.rows[1].name.as_deref(), Some("Log"));
        assert_eq!(log.rows[2].parent_uuid, Some(log.document_uuid.clone()));
        let listed: Vec<bool> = log.rows.iter().map(|r| r.is_place).collect();
        assert_eq!(listed, [true, false, true], "all but the title's heading");
        let keyed = log.sections[1..]
            .iter()
            .filter(|s| s.uuid.is_some())
            .count();
        assert_eq!(keyed, 2, "the title's heading still has its anchor");
        for (path, text, kept) in [
            ("Log.md", "## Log\n", "## Log"),
            ("Log.md", "# Another\n", "# Another"),
            ("Log.md", "Text first.\n# Log\n", "# Log"),
            ("Log.md", "# Intro\n# Log\n", "# Log"),
        ] {
            let (page, _) = drawn(path, text);
            assert!(page.contains(kept), "{text:?}: {page}");
        }
    }

    /// A note is a document, which is created no later than its file
    /// was modified: a date a note is about, written atop it or under a
    /// heading, dates no more than that heading.
    #[test]
    fn the_note_itself_takes_no_date_or_place() {
        let log = alone(
            "Log.md",
            "date:: 2364-04-13\n[Farpoint](geo:-12.5,130.8)\n\n## Later\ndate:: 2364-04-14\n",
        );
        assert_eq!(log.rows[0].created_at, None);
        assert!(log.rows[0].h3.is_none());
        assert_eq!(
            log.rows[1].created_at.as_deref(),
            Some("2364-04-14T00:00:00Z")
        );
        assert!(log.rows[1].h3.is_none());
    }

    /// A date in the note's properties is when the note was created, by
    /// `created`, else `date`, else `published`, even one after the file's
    /// mtime, which is its copy's, and it is what the note sorts by; the
    /// mtime stays when it was modified, and the note's id does not move
    /// with either.
    #[test]
    fn a_date_in_the_properties_is_when_the_note_was_created() {
        let undated = alone("Log.md", "Arrived.\n");
        assert_eq!(undated.rows[0].created_at, None);
        for (properties, created) in [
            ("date: 2364-04-12", "2364-04-12T00:00:00Z"),
            (
                "tags: [log]\ncreated: \"2364-04-12T09:00+01:00\"",
                "2364-04-12T09:00:00+01:00",
            ),
            ("published: '2364-04-11 08:30'", "2364-04-11T08:30:00Z"),
            (
                "published: 2364-04-12\ndate: 2364-04-11\ncreated: 2364-04-10",
                "2364-04-10T00:00:00Z",
            ),
            (
                "published: 2364-04-12\ndate: 2364-04-11",
                "2364-04-11T00:00:00Z",
            ),
            ("date:\npublished: 2364-04-12", "2364-04-12T00:00:00Z"),
            ("date: 2364-04-13T15:45:00Z", "2364-04-13T15:45:00Z"),
            ("created: 2364-05-01", "2364-05-01T00:00:00Z"),
        ] {
            let log = alone("Log.md", &format!("---\n{properties}\n---\nArrived.\n"));
            let row = &log.rows[0];
            assert_eq!(row.created_at.as_deref(), Some(created), "{properties}");
            assert_eq!(row.modified_at.as_deref(), Some("2364-04-13T15:45:00Z"));
            assert_eq!(row.touched_at.as_deref(), Some(created), "{properties}");
            assert_eq!(log.document_uuid, undated.document_uuid);
            assert!(log.problems.is_empty(), "{:?}", log.problems);
            let front = log.front.draw();
            assert!(
                front.contains(&format!("created_at: \"{created}\"\n")),
                "{front}"
            );
        }
    }

    /// A date in the properties that is no date is a problem naming the
    /// key and what it says, and the note renders with no `created_at`; a
    /// later key is not read in its place.
    #[test]
    fn a_date_in_the_properties_that_is_no_date_is_a_problem() {
        for (properties, key, said) in [
            (
                "created: stardate 41153.7\ndate: 2364-04-13",
                "created",
                "stardate 41153.7",
            ),
            ("date: 2364-13-01", "date", "2364-13-01"),
        ] {
            let log = alone("Log.md", &format!("---\n{properties}\n---\nArrived.\n"));
            assert_eq!(log.rows[0].created_at, None, "{properties}");
            assert!(join(&log.sections).contains("Arrived."));
            assert!(!log.front.draw().contains("created_at"));
            let found: Vec<_> = log
                .problems
                .iter()
                .map(|p| {
                    (
                        p.field.as_deref(),
                        p.sample.as_str(),
                        p.scope_key.as_str(),
                        p.item_uuid.as_deref(),
                    )
                })
                .collect();
            let doc = log.document_uuid.as_str();
            assert_eq!(found, vec![(Some(key), said, doc, Some(doc))]);
        }
    }

    /// A date or a place that is none is a problem naming what was
    /// written, and the row keeps no date or place. The problem is the
    /// note's, about the heading: keyed by the note's path, the store
    /// filed it under no node and never cleared it.
    #[test]
    fn a_marker_that_is_no_date_or_place_is_a_problem() {
        let log = alone(
            "Log.md",
            "## Later\ndate:: the next day\n[Nowhere](geo:95,0)\n",
        );
        assert_eq!(log.rows[1].created_at, None);
        assert_eq!(log.rows[1].h3, None);
        for p in &log.problems {
            assert_eq!(p.scope_key, log.document_uuid, "{p:?}");
            assert_eq!(p.item_uuid.as_deref(), Some(log.rows[1].uuid.as_str()));
        }
        let mut said: Vec<_> = log
            .problems
            .iter()
            .map(|p| (p.field.as_deref(), p.sample.as_str()))
            .collect();
        said.sort();
        assert_eq!(
            said,
            vec![
                (Some("created_at"), "the next day"),
                (Some("location"), "[Nowhere](geo:95,0)"),
            ]
        );
    }

    /// A tag the note leaves open is closed at the note's end, and the
    /// file name is text, not markup.
    #[test]
    fn markup_a_note_leaves_open_is_closed_and_its_name_is_text() {
        let md = alone("<b>x & co.md", "```\nunclosed");
        let page = join(&md.sections);
        assert!(page.contains("&lt;b&gt;x &amp; co"), "{page}");
        assert!(page.trim_end().ends_with("```"), "{page}");
    }

    /// A heading's `{#id}` keys its row, so renaming the heading keeps
    /// it, and is not drawn; a second heading with that id is known by
    /// its text, and a problem says so.
    #[test]
    fn a_headings_id_keys_its_row_and_is_not_drawn() {
        let text = "## Warp core {#engines}\n\nEjected.\n\n## Nacelles ^engines\n\nFine.\n";
        let engines =
            headings::section_id("notes", NoteKey::Path("Log.md"), HeadingKey::Id("engines")).uuid;
        let nacelles = headings::section_id(
            "notes",
            NoteKey::Path("Log.md"),
            HeadingKey::Text {
                key: "nacelles",
                nth: 1,
            },
        )
        .uuid;
        for (written, name) in [
            (text.to_string(), "Warp core"),
            (text.replace("Warp core", "Antimatter"), "Antimatter"),
        ] {
            let doc = alone("Log.md", &written);
            let row = doc
                .rows
                .iter()
                .find(|r| r.uuid == engines)
                .expect("the heading's row");
            assert_eq!(row.name.as_deref(), Some(name));
            let page = join(&doc.sections);
            assert!(
                page.contains(&format!("## {name}\n")) && !page.contains("{#engines}"),
                "{page}"
            );
            assert!(doc.rows.iter().any(|r| r.uuid == nacelles));
            let repeated: Vec<_> = doc
                .problems
                .iter()
                .filter(|p| p.field.as_deref() == Some("id"))
                .collect();
            assert_eq!(repeated.len(), 1, "{:?}", doc.problems);
            assert_eq!(repeated[0].item_uuid.as_deref(), Some(nacelles.as_str()));
            assert_eq!(repeated[0].scope_key, doc.document_uuid);
            assert!(repeated[0].sample.contains(name), "{:?}", repeated[0]);
        }
    }

    /// A note's `id:` keys it, so a move keeps it, unless a note before it
    /// by path gives that id too: that one is known by its path, and a
    /// problem names the note that has the id.
    #[test]
    fn a_notes_id_keys_it_unless_an_earlier_note_gives_it() {
        let text = "---\nid: warp-core\n---\nHolding at 98%.\n";
        let vault = vault(
            &[("Bridge/Warp core.md", text), ("Engineering/Core.md", text)],
            &[],
        );
        let first = among("Bridge/Warp core.md", text, &vault, None);
        assert_eq!(
            first.document_uuid,
            note_id("notes", NoteKey::Id("warp-core")).uuid
        );
        assert!(first.problems.is_empty(), "{:?}", first.problems);
        let second = among("Engineering/Core.md", text, &vault, None);
        assert_eq!(
            second.document_uuid,
            note_id("notes", NoteKey::Path("Engineering/Core.md")).uuid
        );
        assert_eq!(second.problems.len(), 1, "{:?}", second.problems);
        assert!(second.problems[0].sample.contains("Bridge/Warp core.md"));
    }
}
