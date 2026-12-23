//! The `pdf` render side: convert each identified document to markdown
//! and emit it with its `datalib_nodes`.

pub mod convert;
pub mod datalib_nodes;

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};

use datalib_etl::blob_cas::blake3_hex;
use datalib_etl::progress::Progress;
use datalib_etl::run_problems;
use datalib_etl_render::blocks::{em, markdown, name, Block};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::{Input, RawRange, RenderUnit, RenderUnits};
use datalib_etl_render::section::{msg_class, Section, PAGE_PART};
use datalib_etl_render::words::of_markdown;
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};

pub use convert::RENDER_VERSION;
use datalib_etl_pdf::ingest::{RawDb, RenderTarget};

pub struct RenderSummary {
    pub converted: usize,
    pub failed: usize,
    /// Documents whose file no longer holds the bytes they are named by.
    /// Each is emitted as a stand-in: its document row, a page saying why
    /// its pages are missing, and a problem row.
    pub changed: usize,
    /// The documents whose conversion failed, by blake3. Their pages are
    /// stale rather than gone.
    pub failed_blake3s: std::collections::HashSet<String>,
    /// Each failure, for the processor to record as the document's
    /// problem and its render unit's failure.
    pub failures: Vec<Failure>,
}

pub struct Failure {
    pub blake3: String,
    pub doc_uuid: String,
    pub error: String,
}

/// Load the work list. Split from [`render_targets`] so the async
/// database work finishes before the non-`Send` document sink enters
/// scope — otherwise the whole render future is non-`Send` and cannot
/// be driven by the `#[async_trait]` processor.
/// **`None` means the store could not be read**, which is not the same as
/// a corpus with nothing in it.
pub async fn load_targets(raw_dir: &Path) -> Result<Option<Vec<RenderTarget>>> {
    Ok(load(raw_dir, RawRange::cold()).await?.map(|l| l.targets))
}

/// The corpus at one commit, with what the diff since the cursor named.
pub struct Loaded {
    pub targets: Vec<RenderTarget>,
    /// Every folder a PDF is in, at any depth, root-relative, each once.
    pub folders: Vec<String>,
    /// The `pdf_scan_meta` row every document's absolute path comes from.
    pub scan_meta_id: Option<String>,
    pub scan: PdfScan,
}

/// One open of the store for the whole pass: the documents to convert
/// and the diff, at one commit — the driver's when it pinned one.
/// `None` means the store could not be read, which is not the same as
/// a corpus with nothing in it.
pub async fn load(raw_dir: &Path, range: RawRange<'_>) -> Result<Option<Loaded>> {
    let db_path = datalib_etl_pdf::ingest::db_path_for(raw_dir);
    if !db_path.exists() {
        return Ok(None);
    }
    let Some(db) = RawDb::open_reader(&db_path, range.pin).await? else {
        return Ok(None);
    };
    let loaded = async {
        let (scan_meta_id, targets) = match db.scan_root().await? {
            Some((id, root)) => (Some(id), db.convertible_documents(&root).await?),
            // No scan has run against this store yet.
            None => (None, Vec::new()),
        };
        let scan = scan_changed(&db, range).await?;
        Ok::<_, anyhow::Error>(Loaded {
            targets,
            folders: db.folders().await?,
            scan_meta_id,
            scan,
        })
    }
    .await;
    // Closed before returning, on the error path too: the next open of
    // this store is a second connection until this one is gone.
    db.close().await;
    loaded.map(Some)
}

/// The render unit every folder is emitted under. It reads the paths
/// whole, so a PDF added, moved or removed anywhere names it.
pub const FOLDERS_RENDER_UNIT: &str = "folders";
pub const FOLDERS_READ: &[&str] = &["pdf_paths"];

/// What a document reads: its own row, every path that holds its bytes,
/// and the scan row its absolute path is rooted at.
pub fn inputs_of(t: &RenderTarget, scan_meta_id: Option<&str>) -> Vec<Input> {
    let mut inputs = vec![Input::new("pdf_documents", &t.blake3)];
    inputs.extend(t.path_ids.iter().map(|id| Input::new("pdf_paths", id)));
    if let Some(id) = scan_meta_id {
        inputs.push(Input::new("pdf_scan_meta", id));
    }
    inputs
}

/// Every render unit a pass over `to_render` produces, for the processor to
/// declare: the ones looked at, with nothing, then the ones converted,
/// with what they read.
pub fn render_units_of(
    looked_at: Option<&std::collections::HashSet<String>>,
    converted: &[RenderTarget],
    scan_meta_id: Option<&str>,
) -> RenderUnits {
    looked_at
        .into_iter()
        .flatten()
        .map(|blake3| RenderUnit {
            key: blake3.clone(),
            inputs: Vec::new(),
        })
        .chain(converted.iter().map(|t| RenderUnit {
            key: t.blake3.clone(),
            inputs: inputs_of(t, scan_meta_id),
        }))
        .collect()
}

pub fn render_targets(
    targets: &[RenderTarget],
    source_id: &str,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<RenderSummary> {
    render_with(
        targets,
        source_id,
        progress,
        on_doc_complete,
        convert::convert,
    )
}

/// How a document's bytes become pages; a test passes one that fails.
type Convert = fn(&[u8], &Path) -> Result<convert::Converted>;

fn render_with(
    targets: &[RenderTarget],
    source_id: &str,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
    convert: Convert,
) -> Result<RenderSummary> {
    let mut summary = RenderSummary {
        converted: 0,
        failed: 0,
        changed: 0,
        failed_blake3s: Default::default(),
        failures: Vec::new(),
    };
    if targets.is_empty() {
        return Ok(summary);
    }
    progress.set_length(Some(targets.len() as u64));

    for t in targets {
        progress.inc(1);
        let doc_uuid = datalib_nodes::document(
            source_id,
            &t.blake3,
            datalib_nodes::document_stamp(
                t.doc_created_at.as_deref(),
                t.doc_modified_at.as_deref(),
            ),
        )
        .uuid;
        let content = match read_document(t) {
            // pdf-inspector reads bytes anyone can send; a panic in it is
            // this document's failure, not the step's.
            Ok(Some(bytes)) => {
                run_problems::catching_panics(|| convert(&bytes, &t.abs_path)).map(Content::Pages)
            }
            Ok(None) => Ok(Content::FileChanged),
            Err(e) => Err(e),
        };
        let changed = matches!(content, Ok(Content::FileChanged));
        match content.map(|c| render_one(t, c, source_id, &doc_uuid)) {
            Ok(rendered) => {
                if changed {
                    summary.changed += 1;
                } else {
                    summary.converted += 1;
                }
                on_doc_complete(rendered)?;
            }
            Err(e) => {
                // One malformed document must not abort a corpus scan;
                // the failure is the document's problem, recorded by
                // the processor, and a log line beside it.
                summary.failed += 1;
                summary.failed_blake3s.insert(t.blake3.clone());
                summary.failures.push(Failure {
                    blake3: t.blake3.clone(),
                    doc_uuid: doc_uuid.clone(),
                    error: format!("{e:#}"),
                });
                tracing::warn!(
                    path = %t.rel_path, blake3 = %t.blake3, error = %e,
                    "pdf_render_failed"
                );
            }
        }
    }
    Ok(summary)
}

/// Convenience wrapper: load then render. Used by tests and by any
/// caller that does not need the two phases apart.
pub async fn render(
    raw_dir: &Path,
    source_id: &str,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<RenderSummary> {
    // An unreadable store renders nothing. This wrapper does no deleting,
    // so unlike the processor's path it can treat the two alike.
    let targets = load_targets(raw_dir).await?.unwrap_or_default();
    render_targets(&targets, source_id, progress, on_doc_complete)
}

/// The document's bytes, or `None` when its file no longer holds them. The
/// document is its hash, so the markdown filed under it must come from
/// those bytes and no others.
fn read_document(t: &RenderTarget) -> Result<Option<Vec<u8>>> {
    let bytes = fs::read(&t.abs_path).with_context(|| format!("read {}", t.abs_path.display()))?;
    Ok((blake3_hex(&bytes) == t.blake3).then_some(bytes))
}

/// What a document's page holds.
enum Content {
    Pages(convert::Converted),
    /// Its file no longer holds the bytes it is named by, so there is
    /// nothing to convert. The page says so, and so does a problem row,
    /// until the next sync reads the file as it is now.
    FileChanged,
}

const FILE_CHANGED: &str = "This file has changed since the last sync read it, so its pages \
     are not shown. The next sync reads it as it is now.";

/// The document's front matter.
fn front(t: &RenderTarget, title: &str) -> Front {
    let mut front = Front::new()
        .plain("provider", datalib_nodes::PROVIDER)
        .text("blake3", &t.blake3)
        .name("name", title)
        .text_if("author", t.author.as_deref())
        .plain("page_count", t.page_count)
        .text("pdf_type", &t.pdf_type)
        .text("source_path", &t.rel_path);
    if t.copy_count > 1 {
        front = front.plain("copies", t.copy_count);
    }
    front
        .text_if("created_at", t.doc_created_at.as_deref())
        .text_if("modified_at", t.doc_modified_at.as_deref())
}

fn render_one(
    t: &RenderTarget,
    content: Content,
    source_id: &str,
    doc_uuid: &str,
) -> RenderedDocument {
    let title = datalib_nodes::display_title(t.title.as_deref(), &t.rel_path);

    let front = front(t, &title);
    let doc_stamp =
        datalib_nodes::document_stamp(t.doc_created_at.as_deref(), t.doc_modified_at.as_deref());
    let page_uuid = |number| datalib_nodes::page(source_id, &t.blake3, number, doc_stamp).uuid;
    let mut sections = Vec::new();
    let (page_rows, problems) = match content {
        Content::Pages(converted) => {
            let (pages, page_rows) = pages_markdown(&title, &converted.pages, page_uuid, doc_uuid);
            sections.extend(pages);
            // A warning: the document is here, and short of what the file holds.
            let problems = converted.absent.map(|said| {
                ProblemRow::new(
                    source_id,
                    Stage::Render,
                    Scope::Markdown(doc_uuid),
                    Some(doc_uuid),
                    Severity::Warning,
                    Problem::explained(
                        Reason::DeliberateLoss,
                        None,
                        &format!("{}: {said}", t.rel_path),
                    ),
                )
            });
            (page_rows, problems.into_iter().collect())
        }
        Content::FileChanged => {
            let note = Block::Para(vec![em(FILE_CHANGED)]);
            sections.push(Section::says(Some(doc_uuid), vec![heading(&title), note]));
            let problem = ProblemRow::new(
                source_id,
                Stage::Render,
                Scope::Markdown(doc_uuid),
                Some(doc_uuid),
                Severity::Warning,
                Problem::record(
                    Reason::RenderFailed,
                    &format!("{}: {FILE_CHANGED}", t.rel_path),
                ),
            );
            (Vec::new(), vec![problem])
        }
    };

    let meta = datalib_nodes::DocumentMeta {
        blake3: &t.blake3,
        abs_path: &t.abs_path,
        title: t.title.as_deref(),
        author: t.author.as_deref(),
        rel_path: &t.rel_path,
        copy_count: t.copy_count,
        created_at: t.doc_created_at.as_deref(),
        modified_at: t.doc_modified_at.as_deref(),
    };
    let folders = datalib_nodes::folders(source_id, doc_uuid, &t.rel_path, &t.path_ids);
    let mut rows = datalib_nodes::rows_for_document(source_id, &meta, &page_rows, &folders.at);
    let node = datalib_nodes::document_node(source_id, &meta, &folders.at);
    rows[0].set_node(&node);

    RenderedDocument {
        heading: None,
        text_hash_blake3: None,
        document_uuid: doc_uuid.to_string(),
        source_id: source_id.to_string(),
        // The render unit is the raw row, not the document: the id carries a
        // stamp the diff cannot see.
        render_unit_key: Some(t.blake3.clone()),
        render_version: RENDER_VERSION,
        rows,
        sections,
        edges: Vec::new(),
        contact: None,
        filings: folders.filings,
        photos: Vec::new(),
        images: Vec::new(),
        problems,
        front,
    }
}

fn heading(title: &str) -> Block {
    Block::Heading(1, vec![name(title)])
}

/// The document under its title, which is the document's own body: one
/// section per page, a page that could not be read saying so. Returns
/// the sections and each page's number and text, for its node.
fn pages_markdown(
    title: &str,
    pages: &[convert::Page],
    page_uuid: impl Fn(u32) -> String,
    document_uuid: &str,
) -> (Vec<Section>, Vec<(u32, String)>) {
    let mut sections = vec![Section::says(Some(document_uuid), vec![heading(title)])];
    let mut page_rows: Vec<(u32, String)> = Vec::with_capacity(pages.len());
    for p in pages {
        // Each page in a box of its own, so it renders alone.
        let class = msg_class(datalib_nodes::PROVIDER, &[PAGE_PART]);
        let uuid = page_uuid(p.number);
        if p.non_textual {
            // A page we could not read: the note says so to whoever opens
            // the document, and no search finds it, being the same
            // sentence on every such page (`convert::note_for_page`).
            let note = Block::Para(vec![em(&p.text)]);
            sections.push(Section::in_box(&uuid, class, vec![note]));
            page_rows.push((p.number, String::new()));
            continue;
        }
        // pdf-inspector writes the page as markdown, the words in it as
        // the PDF had them.
        sections.push(Section::in_box(&uuid, class, markdown(&p.text)));
        page_rows.push((p.number, of_markdown(&p.text).text));
    }
    (sections, page_rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_render::section::join;

    /// A PDF's title is text; each page is markdown pdf-inspector wrote,
    /// in a wrapper and a section of its own, so the page renders each
    /// alone and a tag one page leaves open cannot reach the next.
    #[test]
    fn each_page_is_a_section_of_its_own_and_the_title_is_text() {
        let pages = [
            convert::Page {
                number: 1,
                text: "## Warp core\n\n<div style=\"display:none\">\n\n```\nphase += 0.5"
                    .to_string(),
                non_textual: false,
            },
            convert::Page {
                number: 2,
                text: "Make it so.".to_string(),
                non_textual: false,
            },
        ];
        let (sections, rows) =
            pages_markdown("<script>x</script> & co", &pages, |n| format!("p{n}"), "o");
        let keys: Vec<Option<&str>> = sections.iter().map(|s| s.uuid.as_deref()).collect();
        assert_eq!(keys, [Some("o"), Some("p1"), Some("p2")], "{sections:#?}");
        assert_eq!(
            sections[0].md(),
            "# &lt;script&gt;x&lt;/script&gt; &amp; co\n\n"
        );
        let first = &join(&sections[1..2]);
        assert!(
            first.contains("\n\n## Warp core\n\n<div style=\"display:none\">\n"),
            "{first}"
        );
        assert!(
            first.contains("phase += 0.5\n```\n\n</div>"),
            "the fence is closed: {first}"
        );
        assert_eq!(
            rows,
            [
                (1, "Warp core\n\nphase += 0.5".to_string()),
                (2, pages[1].text.clone())
            ],
            "the grid keeps the words"
        );
    }

    /// A page that could not be read is a page node all the same, its
    /// piece the note saying so, and no search finds it by the note.
    #[test]
    fn an_unread_page_is_its_own_nodes_body() {
        let pages = [
            convert::Page {
                number: 1,
                text: "Page 1 — no extractable text".to_string(),
                non_textual: true,
            },
            convert::Page {
                number: 2,
                text: "Make it so.".to_string(),
                non_textual: false,
            },
        ];
        let (sections, rows) = pages_markdown("Log", &pages, |n| format!("p{n}"), "o");
        let keys: Vec<Option<&str>> = sections.iter().map(|s| s.uuid.as_deref()).collect();
        assert_eq!(keys, [Some("o"), Some("p1"), Some("p2")], "{sections:#?}");
        assert!(sections[1].md().contains("no extractable text"));
        assert_eq!(rows[0], (1, String::new()));
    }

    /// A file whose conversion gave no page is its title alone, the
    /// document's own body.
    #[test]
    fn a_file_with_no_page_is_its_title_alone() {
        let t = RenderTarget {
            blake3: "b3".into(),
            title: Some("Blank".into()),
            author: None,
            page_count: 1,
            pdf_type: "text".into(),
            doc_created_at: None,
            doc_modified_at: None,
            abs_path: "/corpus/blank.pdf".into(),
            rel_path: "blank.pdf".into(),
            copy_count: 1,
            path_ids: vec!["p1".into()],
        };
        let converted = convert::Converted {
            pages: Vec::new(),
            absent: None,
        };
        let doc_uuid = datalib_nodes::document("pdfs", &t.blake3, None).uuid;
        let md = render_one(&t, Content::Pages(converted), "pdfs", &doc_uuid);
        let nodes: Vec<&str> = md.rows.iter().map(|r| r.uuid.as_str()).collect();
        let strays =
            datalib_etl_render::section::not_node_bodies(&md.document_uuid, &md.sections, &nodes);
        assert!(strays.is_empty(), "{strays:?}");
    }

    /// pdf-inspector reads bytes anyone can send, and a panic in it ended
    /// the step, so no PDF after that one was ever rendered.
    #[test]
    fn a_file_whose_converter_panics_costs_only_that_file() {
        fn panics_on_red_alert(_: &[u8], path: &Path) -> Result<convert::Converted> {
            if path.ends_with("red_alert.pdf") {
                panic!("a parser met bytes it did not expect");
            }
            Ok(convert::Converted {
                pages: Vec::new(),
                absent: None,
            })
        }
        let dir = tempfile::tempdir().unwrap();
        let targets: Vec<RenderTarget> = ["bridge.pdf", "red_alert.pdf", "ten_forward.pdf"]
            .into_iter()
            .map(|name| {
                let abs_path = dir.path().join(name);
                fs::write(&abs_path, name).unwrap();
                RenderTarget {
                    blake3: blake3_hex(name.as_bytes()),
                    title: Some(name.into()),
                    author: None,
                    page_count: 0,
                    pdf_type: "text".into(),
                    doc_created_at: None,
                    doc_modified_at: None,
                    abs_path,
                    rel_path: name.into(),
                    copy_count: 1,
                    path_ids: vec![name.into()],
                }
            })
            .collect();
        let mut rendered = 0;
        let summary = render_with(
            &targets,
            "pdfs",
            &Progress::noop(),
            &mut |_| {
                rendered += 1;
                Ok(())
            },
            panics_on_red_alert,
        )
        .unwrap();
        assert_eq!((rendered, summary.converted, summary.failed), (2, 2, 1));
        let failed = &summary.failures[0];
        assert_eq!(failed.blake3, blake3_hex(b"red_alert.pdf"));
        assert_eq!(
            failed.error,
            "panicked: a parser met bytes it did not expect"
        );
    }

    /// A file that changed since the sync read it is drawn as a note, and
    /// the note is what the store keeps: before, its pieces were the last
    /// render's, so search still found the old pages' words.
    #[test]
    fn a_changed_file_is_kept_as_the_note_it_is_drawn_as() {
        let t = RenderTarget {
            blake3: "b3".into(),
            title: Some("Warp core".into()),
            author: None,
            page_count: 2,
            pdf_type: "text".into(),
            doc_created_at: None,
            doc_modified_at: None,
            abs_path: "/corpus/warp.pdf".into(),
            rel_path: "warp.pdf".into(),
            copy_count: 1,
            path_ids: vec!["p1".into()],
        };
        let md = render_one(&t, Content::FileChanged, "pdfs", "doc");
        assert!(
            !md.sections.is_empty(),
            "the note is a piece the store keeps"
        );
        let kept = join(&md.sections);
        assert!(kept.contains(FILE_CHANGED), "{kept}");
    }
}

/// What the `dolt_diff` scan found, for a caller that will narrow its
/// target list with it.
#[derive(Debug, Clone, Default)]
pub struct PdfScan {
    /// `Some(set)` → convert only documents whose blake3 is in it: the
    /// ones the driver found stale through their declared inputs, plus
    /// the ones the diff named. `None` → convert everything the corpus
    /// holds.
    pub render: Option<std::collections::HashSet<String>>,
    pub new_head: Option<String>,
    pub elapsed: Option<std::time::Duration>,
}

/// Diff the raw store against the cursor to find which documents changed.
///
/// The render unit is the document's blake3, which is also its identity — for
/// this provider "changed" and "different document" are the same
/// statement. `pdf_paths` joins the union because a file appearing at a
/// new path is how a document enters the corpus, even when its bytes
/// were already known. A `pdf_scan_meta` change reaches every document
/// through the row each declared.
async fn scan_changed(db: &RawDb, range: RawRange<'_>) -> Result<PdfScan> {
    let pin = db
        .pin()
        .expect("open_reader returns a pinned handle")
        .clone();
    let scan = datalib_etl::doltlite_raw::scan_render_units(
        db.pool(),
        range.cursor,
        &pin,
        &datalib_etl::doltlite_raw::DiffScanSpec {
            fanout_query: None,
            render_unit_query: "
                SELECT DISTINCT blake3 FROM (
                    SELECT coalesce(to_blake3, from_blake3) AS blake3
                      FROM dolt_diff_pdf_documents
                     WHERE from_ref = ?1 AND to_ref = 'HEAD' AND diff_type != 'unchanged'
                    UNION
                    SELECT coalesce(to_blake3, from_blake3)
                      FROM dolt_diff_pdf_paths
                     WHERE from_ref = ?1 AND to_ref = 'HEAD' AND diff_type != 'unchanged'
                )
                WHERE blake3 IS NOT NULL
            ",
        },
    )
    .await?;
    // The driver names stale render units by blake3, as the diff does.
    Ok(PdfScan {
        render: range.narrow(scan.render.as_ref()),
        new_head: scan.new_head,
        elapsed: scan.scan_elapsed,
    })
}
