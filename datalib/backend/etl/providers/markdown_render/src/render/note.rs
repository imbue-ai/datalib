//! One note as its document and its node.

use std::collections::BTreeSet;
use std::path::Path;

use datalib_etl_doc_common::outline::{outline_of, Document, HeadingNodes};
use datalib_etl_markdown::ingest::schema_raw::MarkdownFileRow;
use datalib_etl_render::blocks::{self, markdown, words, Block};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::kinds::HEADING;
use datalib_etl_render::section::{msg_class, Section, PAGE_PART};
use datalib_etl_render::title::Title;
use datalib_id::{IdNamespace, Identity};
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_schema::providers::Provider;
use datalib_schema::row_images::RowImage;
use datalib_uri::file_link;

use super::headings::{self, HeadingKey, NoteKey};
use super::ids::NoteIds;
use super::links::{rewrite, Vault};
use super::markers;
use super::RENDER_VERSION;

pub const PROVIDER: Provider = Provider::Markdown;
pub const SOURCE_LABEL: &str = "Markdown";

/// The `entity_kind` of a note's id. Unlike [`crate::kinds::NOTE`], which is the
/// grid's label and may be reworded, this is part of the uuid.
pub const ENTITY_KIND_NOTE: &str = "note";
pub const ENTITY_KIND_NOTE_ID: &str = "note_id";
pub const ENTITY_KIND_FOLDER: &str = "folder";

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

/// Every folder a note is in, each a place under the one above it.
pub fn folder_nodes(source_id: &str, note_paths: &[String]) -> Vec<DataNodeRow> {
    let folders = datalib_etl_files::folders::above(note_paths.iter().map(String::as_str));
    datalib_etl_render::folders::nodes(source_id, &folders, &|p| folder_id(source_id, p))
}

/// A note's text cut at its headings: a section for what comes before
/// its first heading and one for each heading on, each drawn alone with
/// its links pointed at what they name; a row for each heading, in the
/// note, under the nearest heading above it of a higher level; and the
/// images the links name, by their BLAKE3.
#[derive(Default)]
struct Body {
    /// What the note says above its first heading: the note's own.
    before: Vec<Block>,
    /// Each heading's part.
    sections: Vec<Section>,
    headings: Vec<DatalibNode>,
    images: BTreeSet<String>,
}

/// The latitude and longitude of a marked place, or `None` and a problem
/// naming the link that is not one.
fn place_of(
    marked: Option<Result<(f64, f64), String>>,
    source_id: &str,
    document_uuid: &str,
    uuid: &str,
    problems: &mut Vec<ProblemRow>,
) -> Option<(f64, f64)> {
    match marked? {
        Ok(fix) => Some(fix),
        Err(written) => {
            problems.push(ProblemRow::new(
                source_id,
                Stage::Render,
                Scope::Markdown(document_uuid),
                Some(uuid),
                Severity::Warning,
                Problem::field("location", Reason::CoercionFailed, &written),
            ));
            None
        }
    }
}

/// The note's [`Body`]. A heading's section is boxed under its row's
/// uuid ([`headings::section_id`]), so a link to the heading opens the
/// note there. Its `date::` line is drawn as a date chip, and a `#`
/// heading the note opens with that says its `title` again is not drawn:
/// the page's title says it already.
#[allow(clippy::too_many_arguments)]
fn cut_body(
    source_id: &str,
    note: &MarkdownFileRow,
    title: &str,
    body: &str,
    (key, ids): (NoteKey<'_>, &NoteIds),
    in_library: &Document,
    vault: &Vault,
    problems: &mut Vec<ProblemRow>,
) -> Body {
    let mut out = Body::default();
    let pieces = headings::cut(body);
    let outline = outline_of(
        pieces
            .iter()
            .enumerate()
            .filter_map(|(i, (heading, text))| {
                let level = u8::try_from(heading.as_ref()?.level).ok()?;
                Some((i, level, headings::title(text)?.to_string()))
            }),
    );
    let nodes = HeadingNodes::new(HEADING, outline, source_id, in_library, |h| {
        let heading = match ids.at(h.at).and_then(|x| x.id.as_deref()) {
            Some(id) => HeadingKey::Id(id),
            None => HeadingKey::Text {
                key: &h.key,
                nth: h.nth,
            },
        };
        headings::section_id(source_id, key, heading)
    });
    for repeated in &ids.repeated {
        let Some(node) = nodes.starting_at(repeated.at) else {
            continue;
        };
        problems.push(repeated_id(
            source_id,
            &in_library.node.uuid,
            &node.uuid,
            &format!(
                "the id `{}` is also the heading `{}`'s, above; this heading is known by its text",
                repeated.id, repeated.first
            ),
        ));
    }
    for (i, (heading, text)) in pieces.into_iter().enumerate() {
        if text.trim().is_empty() {
            continue;
        }
        let (line, under) = text.split_at(text.find('\n').map_or(text.len(), |n| n + 1));
        let marked = heading
            .as_ref()
            .map(|_| markers::read(under))
            .unwrap_or_default();
        let line = match (&heading, headings::written(line), headings::title(line)) {
            (None, ..) => line.to_string(),
            (Some(h), ..)
                if h.level == 1
                    && out.before.is_empty()
                    && out.sections.is_empty()
                    && h.key == headings::key(title) =>
            {
                String::new()
            }
            (Some(h), Some(written), Some(name)) if written != name => {
                format!("{} {name}\n", "#".repeat(h.level))
            }
            _ => line.to_string(),
        };
        let (before, date, after) = markers::around_date(under, &marked);
        let mut drawn = |text: &str| {
            let drawn = rewrite(text.trim_end(), &note.id, vault);
            out.images.extend(drawn.images);
            markdown(&drawn.text)
        };
        let mut says = drawn(&format!("{line}{before}"));
        says.extend(date.map(|date| Block::Para(vec![date])));
        says.extend(drawn(after));
        let section = match nodes.starting_at(i) {
            None => {
                assert_eq!(
                    i, 0,
                    "only the text above the first heading is in no heading"
                );
                out.before = says;
                continue;
            }
            Some(node) => {
                let place = place_of(
                    marked.place,
                    source_id,
                    &in_library.node.uuid,
                    &node.uuid,
                    problems,
                );
                out.headings.extend(
                    DatalibNode::builder()
                        .node(node)
                        .provider(PROVIDER)
                        .source_label(SOURCE_LABEL)
                        .created_at(marked.date)
                        .geo(place)
                        .words(words(&says).text)
                        .document_uuid(in_library.inside.parent_uuid.clone())
                        .build_or_record(source_id, &in_library.node.uuid, problems),
                );
                Section::in_box(&node.uuid, msg_class(PROVIDER, &[PAGE_PART]), says)
            }
        };
        out.sections.push(section);
    }
    out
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

/// A problem saying an id is not used because something else has it, so
/// `uuid`'s row is known by its path or its text.
fn repeated_id(source_id: &str, document_uuid: &str, uuid: &str, why: &str) -> ProblemRow {
    ProblemRow::new(
        source_id,
        Stage::Render,
        Scope::Markdown(document_uuid),
        Some(uuid),
        Severity::Warning,
        Problem::explained(Reason::Ignored, Some("id".to_string()), why),
    )
}

pub fn render_note(
    source_id: &str,
    note: &MarkdownFileRow,
    root: Option<&Path>,
    vault: &Vault,
) -> RenderedDocument {
    let key = vault.note_key(&note.id);
    let ids = vault.ids_of(&note.id);
    let id = note_id(source_id, key);
    let title = title_of(&note.id);
    let url = root.and_then(|r| file_link(&r.join(&note.id)));
    let (properties, body) = split_properties(&note.text);
    let mut problems: Vec<ProblemRow> = Vec::new();
    let created = properties
        .map_or(Ok(None), created_in)
        .unwrap_or_else(|problem| {
            // Scoped by the document, which is what the render store clears
            // a document's problems and files them as nodes by.
            problems.push(ProblemRow::new(
                source_id,
                Stage::Render,
                Scope::Markdown(&id.uuid),
                Some(&id.uuid),
                Severity::Warning,
                *problem,
            ));
            None
        });

    let front = Front::new()
        .name("name", &title)
        .plain("provider", PROVIDER)
        .text("source_label", SOURCE_LABEL)
        .plain("document_uuid", &id.uuid)
        .text("source_path", &note.id)
        .text_if("created_at", created.as_deref())
        .text_if("modified_at", note.modified_at.as_deref());
    let head = Title {
        text: &title,
        suffix: None,
        document_uuid: Some(&id.uuid),
        // The file's link names where the folder is now; in the page's
        // text, moving the folder would change every page.
        source_url: None,
    };
    // Each piece is drawn alone, so nothing the note's own markup leaves
    // open reaches past it.
    let mut own = vec![head.block()];
    own.extend(blocks::code("yaml", properties.unwrap_or("")));
    if let (Some(given), NoteKey::Path(_)) = (&ids.note, key) {
        let holder = vault.holder_of(given).unwrap_or_default();
        problems.push(repeated_id(
            source_id,
            &id.uuid,
            &id.uuid,
            &format!("the id `{given}` is also `{holder}`'s; this note is known by its path"),
        ));
    }
    let at = datalib_etl_render::folders::of_file(&note.id, &|p| folder_id(source_id, p));
    let node = DataNodeRow::new(&id.uuid, source_id, crate::kinds::NOTE)
        .named(Some(title.clone()))
        .upstream(id.entity_kind, id.natural_key.clone(), None);
    let in_library = Document::new(node, &at);
    let body = cut_body(
        source_id,
        note,
        &title,
        body.trim_end(),
        (key, ids),
        &in_library,
        vault,
        &mut problems,
    );
    own.extend(body.before);
    let mut sections = vec![Section::says(Some(&id.uuid), own)];
    sections.extend(body.sections);
    let images = body
        .images
        .into_iter()
        .map(|blake3| RowImage {
            row_uuid: id.uuid.clone(),
            blake3,
            blob_step: vault.blob_step().to_string(),
            part_of: None,
        })
        .collect();

    let said: Vec<Block> = sections.iter().flat_map(|s| s.says.clone()).collect();
    let row = DatalibNode::builder()
        .node(&in_library.node)
        .provider(PROVIDER)
        .source_label(SOURCE_LABEL)
        .is_document(true)
        .item_count(Some(1))
        .created_at(created.clone())
        .modified_at(note.modified_at.clone())
        .touched_at(created)
        .words(words(&said).text)
        .source_url(url)
        .document_uuid(Some(id.uuid.clone()))
        .build_or_record(source_id, &id.uuid, &mut problems);

    RenderedDocument {
        heading: None,
        text_hash_blake3: None,
        document_uuid: id.uuid.clone(),
        source_id: source_id.to_string(),
        render_unit_key: Some(note.id.clone()),
        render_version: RENDER_VERSION,
        rows: row.into_iter().chain(body.headings).collect(),
        sections,
        front,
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
    use datalib_etl_render::section::join;

    fn note(id: &str, text: &str) -> MarkdownFileRow {
        MarkdownFileRow {
            id: id.into(),
            blake3: "ab".into(),
            size_bytes: text.len() as i64,
            modified_at: Some("2364-04-13T15:45:00Z".into()),
            text: text.into(),
        }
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
        let md = render_note(
            "notes",
            &note(
                "Bridge/Warp core.md",
                "---\ntags: [engineering]\n---\nAntimatter at 98%.\n",
            ),
            Some(Path::new("/vault")),
            &Vault::default(),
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
        assert!(row.is_document);
        assert_eq!(row.uuid, md.document_uuid);
        assert_eq!(
            row.source_url.as_deref(),
            Some("file:///vault/Bridge/Warp%20core.md")
        );
        assert_eq!(md.render_unit_key.as_deref(), Some("Bridge/Warp core.md"));
        let in_library = render_note(
            "notes",
            &note("Bridge/Warp core.md", "Antimatter at 98%.\n"),
            Some(Path::new("inputs/vault")),
            &Vault::default(),
        );
        assert_eq!(
            in_library.rows[0].source_url.as_deref(),
            Some("datalib:file/inputs/vault/Bridge/Warp%20core.md")
        );
    }

    /// A vault's folders are levels of the Library tree: each folder a
    /// place under the one above it, and a note in its folder. A note at
    /// the vault's top sits at the top.
    #[test]
    fn a_note_sits_in_its_folder_and_each_folder_in_its_parent() {
        let paths = [
            "Captain's log.md",
            "Crew/Away team/Data.md",
            "Crew/Riker.md",
        ]
        .map(String::from);
        let folders: Vec<(Option<String>, Option<String>)> = folder_nodes("notes", &paths)
            .into_iter()
            .map(|n| {
                assert!(n.is_place && n.kind == datalib_etl_render::kinds::FOLDER);
                assert_eq!(n.place_uuid, n.parent_uuid);
                (n.name, n.parent_uuid)
            })
            .collect();
        let id = |p: &str| Some(folder_id("notes", p).uuid);
        assert_eq!(
            folders,
            [
                (Some("Crew".to_string()), None),
                (Some("Away team".to_string()), id("Crew")),
            ]
        );

        let data = render_note("notes", &note(&paths[1], "x"), None, &Vault::default());
        let row = &data.rows[0];
        assert_eq!(row.parent_uuid, id("Crew/Away team"));
        assert_eq!(row.place_uuid, id("Crew/Away team"));
        let log = render_note("notes", &note(&paths[0], "x"), None, &Vault::default());
        assert_eq!(log.rows[0].parent_uuid, None);
    }

    /// An edit moves the mtime; the note's id must not move with it.
    #[test]
    fn a_note_is_its_path_whatever_it_says_or_when() {
        let a = render_note("notes", &note("log.md", "one"), None, &Vault::default());
        let mut edited = note("log.md", "two");
        edited.modified_at = Some("2370-01-01T00:00:00Z".into());
        let b = render_note("notes", &edited, None, &Vault::default());
        assert_eq!(a.document_uuid, b.document_uuid);
        assert_ne!(
            a.document_uuid,
            render_note("notes", &note("Log.md", "one"), None, &Vault::default()).document_uuid
        );
    }

    /// A note carries each image its links name, once, under its own row,
    /// by the BLAKE3 its bytes are kept under; an image whose bytes are
    /// not held, and a note it links to, are not carried.
    #[test]
    fn a_note_carries_the_images_it_names() {
        let vault = Vault::new(
            "notes",
            "notes/ingest",
            ["Crew/Data/Spot.md"],
            [
                ("Attachments/spot.png", Some("5907")),
                ("Attachments/lost.png", None),
            ],
        );
        let log = render_note(
            "notes",
            &note(
                "Captain's log.md",
                "![[spot.png]]\n\n## Away team\n\n![Spot](Attachments/spot.png) ![[lost.png]] [[Spot]]\n",
            ),
            None,
            &vault,
        );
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
        let vault = Vault::new(
            "notes",
            "notes/ingest",
            ["Bridge/Warp core.md", "Captain's log.md"],
            [],
        );
        let core = render_note(
            "notes",
            &note(
                "Bridge/Warp core.md",
                "Holding at 98%.\n\n## Diagnostics\n\n```text\n# matrix: aligned\n```\n\n## Diagnostics\n\nAgain.\n",
            ),
            None,
            &vault,
        );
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

        let log = render_note(
            "notes",
            &note("Captain's log.md", "See [[Warp core#Diagnostics]]."),
            None,
            &vault,
        );
        let link = join(&log.sections);
        let target = format!("datalib:node/{}", keyed[0]);
        assert!(link.contains(&format!("(<{target}>)")), "{link}");
    }

    /// A heading is a row in its note, named for its text, so the uuid a
    /// link to it names is a node; text before the first heading is none.
    #[test]
    fn each_heading_is_a_row_in_its_note() {
        let vault = Vault::new("notes", "notes/ingest", ["Bridge/Warp core.md"], []);
        let core = render_note(
            "notes",
            &note(
                "Bridge/Warp core.md",
                "Holding at 98%.\n\n## Diagnostics\n\nAligned.\n\n# Repairs ##\n\nNone.\n",
            ),
            None,
            &vault,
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
        let log = render_note(
            "notes",
            &note(
                "Log.md",
                "Before.\n# Volume\n## Chapter 1\nOne.\n### 1.2 Later\nLater.\n\
                 #### 1.2.1 Detail\n## Chapter 2\nTwo.\n# Appendix\n### Loose\n",
            ),
            None,
            &Vault::default(),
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
        let log = render_note(
            "notes",
            &note(
                "Log.md",
                "## Stardate 41153.7\ndate:: 2364-04-13T15:45\n\
                 [Farpoint](geo:-12.5,130.8)\n\nArrived.\n\n\
                 ## Before\n\ndate:: 2364-04-12T09:00+01:00\n\nEarlier.\n\n\
                 ## Undated\n\nNo date here.\ndate:: 2364-05-01\n",
            ),
            None,
            &Vault::default(),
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
            let doc = render_note("notes", &note(path, text), None, &Vault::default());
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
        let log = render_note(
            "notes",
            &note(
                "Log.md",
                "date:: 2364-04-13\n[Farpoint](geo:-12.5,130.8)\n\n## Later\ndate:: 2364-04-14\n",
            ),
            None,
            &Vault::default(),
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
        let undated = render_note(
            "notes",
            &note("Log.md", "Arrived.\n"),
            None,
            &Vault::default(),
        );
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
            let log = render_note(
                "notes",
                &note("Log.md", &format!("---\n{properties}\n---\nArrived.\n")),
                None,
                &Vault::default(),
            );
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
            let log = render_note(
                "notes",
                &note("Log.md", &format!("---\n{properties}\n---\nArrived.\n")),
                None,
                &Vault::default(),
            );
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
        let log = render_note(
            "notes",
            &note(
                "Log.md",
                "## Later\ndate:: the next day\n[Nowhere](geo:95,0)\n",
            ),
            None,
            &Vault::default(),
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
        let md = render_note(
            "notes",
            &note("<b>x & co.md", "```\nunclosed"),
            None,
            &Vault::default(),
        );
        let page = join(&md.sections);
        assert!(page.contains("&lt;b&gt;x &amp; co"), "{page}");
        assert!(page.trim_end().ends_with("```"), "{page}");
    }

    fn with_ids(paths: &[(&str, &str)]) -> Vault {
        Vault::new("notes", "notes/ingest", paths.iter().map(|(p, _)| *p), []).with_ids(
            paths
                .iter()
                .map(|(p, t)| (p.to_string(), super::super::ids::of_note(t))),
        )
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
            let vault = with_ids(&[("Log.md", &written)]);
            let doc = render_note("notes", &note("Log.md", &written), None, &vault);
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
        let vault = with_ids(&[("Bridge/Warp core.md", text), ("Engineering/Core.md", text)]);
        let first = render_note("notes", &note("Bridge/Warp core.md", text), None, &vault);
        assert_eq!(
            first.document_uuid,
            note_id("notes", NoteKey::Id("warp-core")).uuid
        );
        assert!(first.problems.is_empty(), "{:?}", first.problems);
        let second = render_note("notes", &note("Engineering/Core.md", text), None, &vault);
        assert_eq!(
            second.document_uuid,
            note_id("notes", NoteKey::Path("Engineering/Core.md")).uuid
        );
        assert_eq!(second.problems.len(), 1, "{:?}", second.problems);
        assert!(second.problems[0].sample.contains("Bridge/Warp core.md"));
    }
}
