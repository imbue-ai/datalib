//! `grid_rows` projection for PDF documents.

use std::path::Path;

use datalib_id::{composite_key, IdNamespace, Identity};
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::filings::FilingRow;
use datalib_schema::grid_rows::{content_hash, preview, GridRow};
use datalib_schema::providers::Provider;
use datalib_time::record_stamp_ms;

pub const PROVIDER: Provider = Provider::Pdf;
pub const SOURCE_LABEL: &str = "PDF";
pub const KIND_DOCUMENT: &str = "PDF Document";
pub const KIND_PAGE: &str = "PDF Page";
pub const KIND_FOLDER: &str = "Folder";

/// `grid_rows.upstream_entity_kind` values — the `entity_kind` component
/// of the `datalib_id` recipe, in the provider's own vocabulary.
/// Distinct from `KIND_*` above, which are display labels for the
/// grid's Kind column: those may be reworded freely, these may not,
/// because `uuid` is derived from them.
pub const ENTITY_KIND_DOCUMENT: &str = "document";
pub const ENTITY_KIND_PAGE: &str = "page";
pub const ENTITY_KIND_FOLDER: &str = "folder";

pub const ID_NAMESPACE: IdNamespace = IdNamespace::Pdf;

/// Content-scoped: identity is the bytes, so the same PDF found twice
/// under a source's trees is one row. `when` is the stamp the row
/// stores — the PDF's own creation or modification date, read from its
/// Info dictionary, so a function of the same bytes — and the id
/// carries it. Nothing here may depend on scan order, the file's path
/// or the clock.
fn identity(
    source_id: &str,
    entity_kind: &'static str,
    natural_key: String,
    when: Option<&str>,
) -> Identity {
    Identity::mint(
        ID_NAMESPACE,
        source_id,
        None,
        entity_kind,
        natural_key,
        when.and_then(record_stamp_ms),
    )
}

pub fn document(source_id: &str, blake3: &str, when: Option<&str>) -> Identity {
    identity(source_id, ENTITY_KIND_DOCUMENT, blake3.to_string(), when)
}

/// A folder under the source's root, by its root-relative path
/// (`Missions/Borg`): the folders are what the paths say, so the path is
/// the key, and a folder renamed on disk is a new one.
pub fn folder(source_id: &str, path: &str) -> Identity {
    identity(source_id, ENTITY_KIND_FOLDER, path.to_string(), None)
}

/// A folder's node, under the folder its path is in: every folder is a
/// place and nothing above it is read together.
fn folder_node(source_id: &str, path: &str) -> DataNodeRow {
    let id = folder(source_id, path);
    let (parent, name) = match path.rsplit_once('/') {
        Some((parent, name)) => (Some(folder(source_id, parent).uuid), name),
        None => (None, path),
    };
    DataNodeRow::new("", id.uuid, source_id, KIND_FOLDER)
        .named(Some(name.to_string()))
        .upstream(id.entity_kind, id.natural_key, None)
        .place()
        .under(&Lineage {
            parent_uuid: parent.clone(),
            read_uuid: None,
            place_uuid: parent,
        })
}

/// Every folder of the tree, each once: `paths` are root-relative and
/// hold their parents.
pub fn folder_nodes(source_id: &str, paths: &[String]) -> Vec<DataNodeRow> {
    paths.iter().map(|p| folder_node(source_id, p)).collect()
}

/// Where a PDF sits among the folders under the source's root, which
/// [`folder_nodes`] lists. A document is its bytes, so the same PDF can be
/// at several paths: it sits in the folder of its first path (`rel_path`,
/// the least), and is filed under the folder of every other, so each
/// folder lists what is in it. A PDF at the root sits at the top.
pub struct Folders {
    /// Where the document sits.
    pub at: Lineage,
    pub filings: Vec<FilingRow>,
}

pub fn folders(source_id: &str, md: &str, rel_path: &str, paths: &[String]) -> Folders {
    let chain = |path: &str| {
        let dir = path.rsplit_once('/').map(|(dir, _file)| dir);
        let uuid = dir.map(|d| folder(source_id, d).uuid);
        Lineage {
            parent_uuid: uuid.clone(),
            read_uuid: None,
            place_uuid: uuid,
        }
    };
    let at = chain(rel_path);
    let mut filings: Vec<FilingRow> = Vec::new();
    for path in paths.iter().filter(|p| p.as_str() != rel_path) {
        let Some(under) = chain(path).parent_uuid else {
            continue;
        };
        let new = Some(&under) != at.parent_uuid.as_ref()
            && !filings.iter().any(|f| f.under_uuid == under);
        if new {
            filings.push(FilingRow::new(md, md, &under));
        }
    }
    Folders { at, filings }
}

pub fn page(source_id: &str, blake3: &str, number: u32, when: Option<&str>) -> Identity {
    identity(
        source_id,
        ENTITY_KIND_PAGE,
        composite_key(&[blake3, &number.to_string()]),
        when,
    )
}

/// The stamp a document's rows store: the authored creation date, else
/// the modification date — the file existed by then. Never "now": an
/// ingest timestamp masquerading as an authored one would sort the
/// whole corpus to today.
pub fn document_stamp<'a>(
    created_at: Option<&'a str>,
    modified_at: Option<&'a str>,
) -> Option<&'a str> {
    created_at.or(modified_at)
}

pub struct DocumentMeta<'a> {
    pub blake3: &'a str,
    /// Absolute path of a representative copy on disk. Becomes the row's
    /// `source_url` as a `file://` URL — see [`file_url`].
    pub abs_path: &'a Path,
    pub title: Option<&'a str>,
    /// Info `/Author` or XMP `dc:creator`. Usually `None`.
    pub author: Option<&'a str>,
    /// Representative root-relative path, for display.
    pub rel_path: &'a str,
    /// How many paths currently hold these bytes.
    pub copy_count: i64,
    /// ISO-8601 with offset, from the PDF's Info dictionary.
    pub created_at: Option<&'a str>,
    pub modified_at: Option<&'a str>,
}

/// Display title: the PDF's own title if it has a usable one, else the
/// filename. Many PDFs carry a `Title` that is a LaTeX temp name or the
/// producing application's boilerplate, so a title that looks like a
/// path or is a bare extension-less duplicate of the filename is not an
/// improvement over the filename itself.
pub fn display_title(title: Option<&str>, rel_path: &str) -> String {
    let filename = rel_path.rsplit('/').next().unwrap_or(rel_path);
    match title.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) if !t.contains('/') && !t.contains('\\') => t.to_string(),
        _ => filename.to_string(),
    }
}

pub fn file_url(abs: &Path) -> Option<String> {
    url::Url::from_file_path(abs).ok().map(|u| u.to_string())
}

/// Hard ceiling from `grid_rows.author`'s `VARCHAR(255)`. We stay well
/// under it — see [`display_author`].
const AUTHOR_MAX: usize = 120;

pub fn display_author(author: Option<&str>) -> Option<String> {
    let a = author.map(str::trim).filter(|s| !s.is_empty())?;
    if let Some((first, _rest)) = a.split_once(';') {
        let first = first.trim();
        if !first.is_empty() {
            return Some(format!("{first} et al."));
        }
    }
    if a.chars().count() > AUTHOR_MAX {
        let short: String = a.chars().take(AUTHOR_MAX - 1).collect();
        return Some(format!("{short}…"));
    }
    Some(a.to_string())
}

/// The document as a container, read together, in the folder `at`
/// ([`folders`]).
pub fn document_node(source_id: &str, meta: &DocumentMeta<'_>, at: &Lineage) -> DataNodeRow {
    let when = document_stamp(meta.created_at, meta.modified_at);
    let doc = document(source_id, meta.blake3, when);
    DataNodeRow::new(&doc.uuid, &doc.uuid, source_id, KIND_DOCUMENT)
        .named(Some(display_title(meta.title, meta.rel_path)))
        .upstream(doc.entity_kind, doc.natural_key, None)
        .read_together()
        .under(at)
}

/// Build the row set for one document: the document row followed by one
/// row per page, in page order. The document sits in the folder `at`.
pub fn rows_for_document(
    source_id: &str,
    meta: &DocumentMeta<'_>,
    pages: &[(u32, String)],
    at: &Lineage,
) -> Vec<GridRow> {
    let when = document_stamp(meta.created_at, meta.modified_at);
    let doc = document(source_id, meta.blake3, when);
    let doc_uuid = doc.uuid.clone();
    let title = display_title(meta.title, meta.rel_path);
    let author = display_author(meta.author);
    // NULL rather than a bare path when the URL can't be formed; a
    // half-valid link is worse than an absent one.
    let source_url = file_url(meta.abs_path);

    let mut rows = Vec::with_capacity(pages.len() + 1);

    // The document row's body is the title plus its location, not the
    // whole document: the per-page rows carry the pages.
    let doc_body = if meta.copy_count > 1 {
        format!("{title} ({} copies)", meta.copy_count)
    } else {
        title.clone()
    };
    rows.push(GridRow {
        uuid: doc_uuid.clone(),
        provider: PROVIDER.as_str().into(),
        kind: KIND_DOCUMENT.into(),
        source_label: SOURCE_LABEL.into(),
        is_document: true,
        created_at: when.map(str::to_string),
        modified_at: meta.modified_at.map(str::to_string),
        // The builder's rule, by hand: this file builds its rows directly.
        touched_at: meta.modified_at.or(when).map(str::to_string),
        author: meta.author.map(str::to_string),
        author_handle: None,
        contact: None,
        email: None,
        phone: None,
        account: None,
        project: None,
        org_uuid: None,
        org_name: None,
        channel: None,
        conversation_name: Some(title.clone()),
        conversation_uuid: doc_uuid.clone(),
        parent_uuid: at.parent_uuid.clone(),
        sort_key: when
            .and_then(datalib_time::split_record_stamp)
            .map(|(utc, _)| utc)
            .unwrap_or_default(),
        read_uuid: at.read_uuid.clone(),
        place_uuid: at.place_uuid.clone(),
        message_index: None,
        entire_chat: format!("/chat/{doc_uuid}"),
        preview: preview(&doc_body),
        content_hash: content_hash(&doc_body),
        source_id: None,
        source_url: source_url.clone(),
        git_sha: None,
        // `upstream_account` stays NULL: a content hash needs no further
        // scoping.
        upstream_id: Some(doc.natural_key),
        upstream_entity_kind: Some(doc.entity_kind.to_string()),
        upstream_account: None,
        notion_page_uuid: None,
        notion_block_uuid: None,
        markdown_uuid: Some(doc_uuid.clone()),
        byte_size: None,
        item_count: Some(1),
        diff_status: None,
        diff_changed_columns: None,
        supplied_terms: None,
        image: None,
        latitude: None,
        longitude: None,
        h3: None,
    });

    for (number, text) in pages {
        let page = page(source_id, meta.blake3, *number, when);
        rows.push(GridRow {
            uuid: page.uuid,
            provider: PROVIDER.as_str().into(),
            kind: KIND_PAGE.into(),
            source_label: SOURCE_LABEL.into(),
            is_document: false,
            created_at: when.map(str::to_string),
            // A page has no stamp of its own; the document's modification
            // is the document's to carry.
            modified_at: None,
            touched_at: when.map(str::to_string),
            // Denormalized onto the page rows too, matching how every
            // chat provider stamps the author on each message row so
            // the grid can filter without a join.
            author: author.clone(),
            author_handle: None,
            contact: None,
            email: None,
            phone: None,
            account: None,
            project: None,
            org_uuid: None,
            org_name: None,
            channel: None,
            conversation_name: Some(title.clone()),
            conversation_uuid: doc_uuid.clone(),
            // A page is read with its document, in the PDF's order.
            parent_uuid: Some(doc_uuid.clone()),
            sort_key: format!("{number:010}"),
            read_uuid: Some(doc_uuid.clone()),
            place_uuid: at.place_uuid.clone(),
            message_index: Some(i64::from(*number)),
            entire_chat: format!("/chat/{doc_uuid}"),
            preview: preview(text),
            content_hash: content_hash(text),
            source_id: None,
            source_url: source_url.clone(),
            git_sha: None,
            upstream_id: Some(page.natural_key),
            upstream_entity_kind: Some(page.entity_kind.to_string()),
            upstream_account: None,
            notion_page_uuid: None,
            notion_block_uuid: None,
            markdown_uuid: Some(doc_uuid.clone()),
            byte_size: None,
            item_count: None,
            diff_status: None,
            diff_changed_columns: None,
            supplied_terms: None,
            image: None,
            latitude: None,
            longitude: None,
            h3: None,
        });
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta<'a>(title: Option<&'a str>, rel: &'a str) -> DocumentMeta<'a> {
        DocumentMeta {
            blake3: "abc123",
            abs_path: Path::new("/corpus/a/b.pdf"),
            title,
            author: Some("Jean-Luc Picard"),
            rel_path: rel,
            copy_count: 1,
            created_at: Some("2024-01-15T10:30:00-08:00"),
            modified_at: None,
        }
    }

    #[test]
    fn ids_are_content_derived_so_a_move_preserves_identity() {
        // Same bytes at a different path must yield the same uuid, or
        // links and search history detach on every `mv`.
        let at = "2024-01-15T10:30:00-08:00";
        let a = document("pdf", "deadbeef", Some(at));
        let b = document("pdf", "deadbeef", Some(at));
        assert_eq!(a.uuid, b.uuid);
        assert_ne!(a.uuid, document("pdf", "cafebabe", Some(at)).uuid);
        assert_eq!(
            datalib_id::stamp_of(&a.uuid),
            datalib_time::record_stamp_ms(at)
        );
    }

    #[test]
    fn page_ids_differ_per_page_and_per_document() {
        assert_ne!(
            page("pdf", "abc", 1, None).uuid,
            page("pdf", "abc", 2, None).uuid
        );
        assert_ne!(
            page("pdf", "abc", 1, None).uuid,
            page("pdf", "xyz", 1, None).uuid
        );
        assert_eq!(page("pdf", "abc", 1, None).natural_key, "abc#1");
    }

    /// The backpointer regenerates the id, for both kinds.
    #[test]
    fn natural_key_regenerates_the_uuid() {
        for got in [
            document("pdf", "abc", Some("2024-01-15T10:30:00-08:00")),
            page("pdf", "abc", 3, None),
        ] {
            assert_eq!(
                got.uuid,
                datalib_id::entity_id_str(
                    ID_NAMESPACE,
                    "pdf",
                    None,
                    got.entity_kind,
                    &got.natural_key,
                    got.at,
                ),
            );
        }
    }

    #[test]
    fn document_row_comes_first_then_pages_in_order() {
        let pages = vec![(1, "one".to_string()), (2, "two".to_string())];
        let rows = rows_for_document(
            "pdf",
            &meta(Some("Paper"), "a/b.pdf"),
            &pages,
            &Lineage::top(),
        );
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].kind, KIND_DOCUMENT);
        assert_eq!(rows[1].kind, KIND_PAGE);
        assert_eq!(rows[1].message_index, Some(1));
        assert_eq!(rows[2].message_index, Some(2));
    }

    #[test]
    fn every_page_row_shares_the_document_conversation_uuid() {
        let pages = vec![(1, "one".into()), (2, "two".into())];
        let rows = rows_for_document("pdf", &meta(None, "a/b.pdf"), &pages, &Lineage::top());
        let doc = rows[0].uuid.clone();
        assert!(rows.iter().all(|r| r.conversation_uuid == doc));
    }

    /// A page sits in its document, which is read together, and sorts
    /// by its number: every page carries the document's one stamp.
    #[test]
    fn a_page_sits_in_its_document_in_page_order() {
        let pages = vec![(2, "two".into()), (10, "ten".into())];
        let m = meta(Some("T"), "a.pdf");
        let rows = rows_for_document("pdf", &m, &pages, &Lineage::top());
        let node = document_node("pdf", &m, &Lineage::top());
        assert_eq!(node.uuid, rows[0].uuid);
        assert!(node.read_together && !node.is_place);
        assert_eq!(node.parent_uuid, None);
        assert_eq!(rows[0].parent_uuid, None);
        for page in &rows[1..] {
            assert_eq!(page.parent_uuid.as_deref(), Some(node.uuid.as_str()));
            assert_eq!(page.read_uuid.as_deref(), Some(node.uuid.as_str()));
        }
        assert!(rows[1].sort_key < rows[2].sort_key, "page 2 before page 10");
    }

    #[test]
    fn title_falls_back_to_filename_when_absent_or_pathlike() {
        assert_eq!(display_title(Some("Real Title"), "a/b.pdf"), "Real Title");
        assert_eq!(display_title(None, "a/b.pdf"), "b.pdf");
        assert_eq!(display_title(Some("   "), "a/b.pdf"), "b.pdf");
        // LaTeX and Word both emit paths as titles surprisingly often.
        assert_eq!(display_title(Some("/tmp/x/final.tex"), "a/b.pdf"), "b.pdf");
    }

    #[test]
    fn source_url_is_a_file_url_not_a_bare_path() {
        // Every other provider puts an absolute URL here and the UI
        // calls window.open on it; a relative path navigates the app to
        // nowhere.
        let rows = rows_for_document(
            "pdf",
            &meta(Some("T"), "a/b.pdf"),
            &[(1, "x".into())],
            &Lineage::top(),
        );
        assert_eq!(
            rows[0].source_url.as_deref(),
            Some("file:///corpus/a/b.pdf")
        );
    }

    #[test]
    fn hash_in_a_filename_is_percent_encoded() {
        // Real filename from the corpus this was tested against. A raw
        // `#` truncates the URL at the fragment, silently losing the
        // extension and everything before it.
        let p = Path::new("/c/Imbue Mail - New Order # 101445654.pdf");
        let u = file_url(p).unwrap();
        assert!(u.contains("%23"), "{u}");
        assert!(u.ends_with(".pdf"), "{u}");
        // And it round-trips back to the exact path.
        assert_eq!(url::Url::parse(&u).unwrap().to_file_path().unwrap(), p);
    }

    #[test]
    fn spaces_and_non_ascii_round_trip() {
        let p = Path::new("/c/日本 の 文書.pdf");
        let u = file_url(p).unwrap();
        assert!(!u.contains(' '), "{u}");
        assert_eq!(url::Url::parse(&u).unwrap().to_file_path().unwrap(), p);
    }

    #[test]
    fn a_relative_path_yields_no_url_rather_than_a_broken_one() {
        assert_eq!(file_url(Path::new("relative/x.pdf")), None);
    }

    #[test]
    fn multi_author_lists_collapse_to_et_al() {
        // Real shape from an arXiv paper: 14 names, 165 characters.
        assert_eq!(
            display_author(Some("Cheng Cui; Yubo Zhang; Ting Sun")).as_deref(),
            Some("Cheng Cui et al.")
        );
    }

    #[test]
    fn a_single_name_passes_through_untouched() {
        assert_eq!(
            display_author(Some("Jean-Luc Picard")).as_deref(),
            Some("Jean-Luc Picard")
        );
    }

    #[test]
    fn commas_are_not_treated_as_separators() {
        // `Lo, Kyle` is one person; splitting here would yield "Lo".
        assert_eq!(
            display_author(Some("Lo, Kyle")).as_deref(),
            Some("Lo, Kyle")
        );
    }

    #[test]
    fn blank_and_missing_authors_are_none() {
        assert_eq!(display_author(None), None);
        assert_eq!(display_author(Some("   ")), None);
    }

    #[test]
    fn overlong_single_author_is_truncated_within_the_column() {
        let long = "A".repeat(400);
        let got = display_author(Some(&long)).unwrap();
        assert!(got.chars().count() <= AUTHOR_MAX, "{}", got.chars().count());
        assert!(got.ends_with('…'));
    }

    #[test]
    fn truncation_does_not_split_a_multibyte_character() {
        // Char-boundary truncation, not byte slicing — a panic here
        // would take down the whole render on one CJK-authored PDF.
        let long = "日".repeat(400);
        let got = display_author(Some(&long)).unwrap();
        assert!(got.chars().count() <= AUTHOR_MAX);
    }

    #[test]
    fn author_lands_on_both_document_and_page_rows() {
        let rows = rows_for_document(
            "pdf",
            &meta(Some("T"), "a/b.pdf"),
            &[(1, "x".into())],
            &Lineage::top(),
        );
        assert!(rows
            .iter()
            .all(|r| r.author.as_deref() == Some("Jean-Luc Picard")));
    }

    #[test]
    fn absent_author_is_none_not_empty_string() {
        // An empty string would render as a blank-but-present author
        // chip in the grid; None is the honest encoding of "unknown",
        // and most PDFs never set /Author at all.
        let mut m = meta(None, "a/b.pdf");
        m.author = None;
        let rows = rows_for_document("pdf", &m, &[(1, "x".into())], &Lineage::top());
        assert!(rows.iter().all(|r| r.author.is_none()));
    }

    #[test]
    fn created_at_never_invents_an_ingest_timestamp() {
        let mut m = meta(None, "a/b.pdf");
        m.created_at = None;
        m.modified_at = None;
        let rows = rows_for_document("pdf", &m, &[(1, "x".into())], &Lineage::top());
        assert!(rows.iter().all(|r| r.created_at.is_none()));
    }

    #[test]
    fn modified_at_is_the_fallback_for_created_at() {
        let mut m = meta(None, "a/b.pdf");
        m.created_at = None;
        m.modified_at = Some("2020-02-02T02:02:02+00:00");
        let rows = rows_for_document("pdf", &m, &[(1, "x".into())], &Lineage::top());
        assert_eq!(
            rows[0].created_at.as_deref(),
            Some("2020-02-02T02:02:02+00:00")
        );
    }

    #[test]
    fn duplicate_copies_are_surfaced_in_the_document_row_text() {
        let mut m = meta(Some("Paper"), "a/b.pdf");
        m.copy_count = 3;
        let rows = rows_for_document("pdf", &m, &[], &Lineage::top());
        assert_eq!(rows[0].preview, "Paper (3 copies)");
    }

    #[test]
    fn document_row_does_not_duplicate_page_text() {
        // Otherwise every query matches the doc row as well as the page.
        let pages = vec![(1, "distinctive body text".to_string())];
        let rows = rows_for_document("pdf", &meta(Some("T"), "a/b.pdf"), &pages, &Lineage::top());
        assert!(!rows[0].preview.contains("distinctive body text"));
    }

    /// Each folder is a place under the one above it, named for its own
    /// part of the path, whether or not a PDF is in it.
    #[test]
    fn each_folder_is_a_place_under_its_parent() {
        let paths = ["Missions", "Missions/Borg", "Missions/Borg/empty"].map(String::from);
        let named: Vec<(String, Option<String>, Option<String>)> = folder_nodes("pdf", &paths)
            .iter()
            .map(|n| (n.uuid.clone(), n.name.clone(), n.parent_uuid.clone()))
            .collect();
        let id = |p: &str| folder("pdf", p).uuid;
        assert_eq!(
            named,
            vec![
                (id("Missions"), Some("Missions".into()), None),
                (
                    id("Missions/Borg"),
                    Some("Borg".into()),
                    Some(id("Missions"))
                ),
                (
                    id("Missions/Borg/empty"),
                    Some("empty".into()),
                    Some(id("Missions/Borg"))
                ),
            ]
        );
        assert!(folder_nodes("pdf", &paths)
            .iter()
            .all(|n| n.is_place && n.kind == KIND_FOLDER && n.place_uuid == n.parent_uuid));
    }

    /// A PDF sits in the folder of its first path; a copy elsewhere is
    /// filed under that folder too, and a copy at the root files nothing.
    #[test]
    fn a_pdf_sits_in_its_first_folder_and_is_filed_under_the_others() {
        let paths = vec![
            "Missions/Borg/wolf359.pdf".to_string(),
            "Reports/wolf359.pdf".to_string(),
            "wolf359.pdf".to_string(),
        ];
        let f = folders("pdf", "doc", "Missions/Borg/wolf359.pdf", &paths);
        let id = |p: &str| folder("pdf", p).uuid;
        assert_eq!(f.at.parent_uuid, Some(id("Missions/Borg")));
        assert_eq!(f.at.place_uuid, Some(id("Missions/Borg")));
        let filed: Vec<(&str, &str)> = f
            .filings
            .iter()
            .map(|x| (x.node_uuid.as_str(), x.under_uuid.as_str()))
            .collect();
        assert_eq!(filed, vec![("doc", id("Reports").as_str())]);
    }

    /// A PDF at the root sits at the top, and the document and its pages
    /// carry where it sits.
    #[test]
    fn a_pdf_at_the_root_sits_at_the_top_and_its_rows_carry_its_folder() {
        let top = folders("pdf", "doc", "warp.pdf", &["warp.pdf".to_string()]);
        assert_eq!(top.at, Lineage::top());
        assert!(top.filings.is_empty());

        let m = meta(Some("T"), "Missions/warp.pdf");
        let f = folders(
            "pdf",
            "doc",
            "Missions/warp.pdf",
            &["Missions/warp.pdf".to_string()],
        );
        let rows = rows_for_document("pdf", &m, &[(1, "x".into())], &f.at);
        let node = document_node("pdf", &m, &f.at);
        let missions = folder("pdf", "Missions").uuid;
        assert_eq!(node.parent_uuid.as_deref(), Some(missions.as_str()));
        assert_eq!(rows[0].parent_uuid.as_deref(), Some(missions.as_str()));
        assert!(rows
            .iter()
            .all(|r| r.place_uuid.as_deref() == Some(missions.as_str())));
    }
}
