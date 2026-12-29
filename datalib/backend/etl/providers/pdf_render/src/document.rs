//! One PDF as nodes: the document, whose own body is its title, and each
//! page its conversion gave.

use anyhow::Result;
use datalib_etl_doc_common::in_place;
use datalib_etl_organize::{NodeParts, Row};
use datalib_etl_render::blocks::{em, markdown, name, Block};
use datalib_etl_render::folders;
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::node_parts::DocumentFacts;
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::section::{msg_class, Section, PAGE_PART};
use datalib_etl_render::words::of_markdown;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::{DatalibNode, DatalibNodeBuilder};
use datalib_schema::node_filings::FilingRow;
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_schema::providers::Provider;
use datalib_uri::file_link;

use crate::convert::{Converted, Page};
use crate::{ids, kinds};

pub const SOURCE_LABEL: &str = "PDF";

const FILE_CHANGED: &str = "This file has changed since the last sync read it, so its pages \
     are not shown. The next sync reads it as it is now.";

/// A PDF as the scan found it.
pub struct Found<'a> {
    pub source_id: &'a str,
    /// Its `pdf_documents` row.
    pub row: &'a Row,
    pub at: in_place::Found,
}

impl Found<'_> {
    fn blake3(&self) -> &str {
        self.row.key()
    }

    /// When it was made, else changed: it was there by then. Never when it
    /// was scanned, which would sort the whole folder to today.
    fn stamp(&self) -> Option<&str> {
        let made = self.row.get("doc_created_at");
        made.or(self.row.get("doc_modified_at"))
    }

    fn title(&self) -> String {
        display_title(self.row.get("title"), &self.at.paths[0])
    }

    fn folder(&self, path: &str) -> Lineage {
        folders::of_file(path, &|p| ids::folder(self.source_id, p))
    }

    /// The document and its pages; with nothing `read`, as its file holds
    /// other bytes now, the document alone, saying so.
    pub fn nodes(&self, read: Option<Converted>) -> Result<Vec<NodeParts>> {
        let own = ids::document(self.source_id, self.blake3(), self.stamp());
        let uuid = own.uuid.clone();
        let title = self.title();
        let at = self.folder(&self.at.paths[0]);
        let node = DataNodeRow::new(&uuid, self.source_id, kinds::PDF_DOCUMENT)
            .named(title.clone())
            .upstream(own.entity_kind, own.natural_key, None)
            .under(&at);
        let words = match self.at.paths.len() {
            1 => title.clone(),
            copies => format!("{title} ({copies} copies)"),
        };
        let mut document = self.part(&node, &uuid, |row| {
            row.modified_at(self.row.get("doc_modified_at").map(str::to_string))
                .author(self.row.get("author").map(str::to_string))
                .words(words)
                .is_document(true)
                .item_count(1)
        })?;
        let mut says = vec![Block::Heading(1, vec![name(&title)])];
        says.extend(self.at.notice());
        document.problems.extend(match &read {
            None => {
                says.push(Block::Para(vec![em(FILE_CHANGED)]));
                let what = format!("{}: {FILE_CHANGED}", self.at.paths[0]);
                Some(self.warning(&uuid, Problem::record(Reason::RenderFailed, &what)))
            }
            Some(Converted { absent, .. }) => absent.as_ref().map(|said| {
                let what = format!("{}: {said}", self.at.paths[0]);
                let what = Problem::explained(Reason::DeliberateLoss, None, &what);
                self.warning(&uuid, what)
            }),
        });
        document.section = Some(Section::says(Some(&uuid), says).at(OrderKey::position(0)));
        document.filings = self.filings(&uuid, &at);
        document.document = Some(DocumentFacts {
            front: self.front(&title),
            ..DocumentFacts::default()
        });
        let pages = read.map(|read| read.pages).unwrap_or_default();
        let pages = pages.iter().map(|page| self.page(page, &node));
        std::iter::once(Ok(document)).chain(pages).collect()
    }

    /// `node`, of this document, with what `more` says of it.
    fn part(
        &self,
        node: &DataNodeRow,
        document: &str,
        more: impl FnOnce(DatalibNodeBuilder) -> DatalibNodeBuilder,
    ) -> Result<NodeParts> {
        let row = DatalibNode::builder()
            .node(node)
            .provider(Provider::Pdf)
            .source_label(SOURCE_LABEL)
            .created_at(self.stamp().map(str::to_string))
            .source_url(self.at.file().and_then(|file| file_link(&file)))
            .deleted_upstream_at_utc(self.at.deleted_at.clone())
            .document_uuid(document.to_string());
        NodeParts::built(more(row), self.source_id, document)
    }

    /// A page is read with its document, in the PDF's order, and in a box
    /// of its own, so that a tag one leaves open cannot reach the next.
    fn page(&self, page: &Page, document: &DataNodeRow) -> Result<NodeParts> {
        let own = ids::page(self.source_id, self.blake3(), page.number, self.stamp());
        let uuid = own.uuid.clone();
        let node = DataNodeRow::new(&uuid, self.source_id, kinds::PDF_PAGE)
            .upstream(own.entity_kind, own.natural_key, None)
            .sort_key(format!("{:010}", page.number))
            .under(&Lineage {
                parent_uuid: Some(document.uuid.clone()),
                place_uuid: document.place_uuid.clone(),
            });
        // One we could not read says the same as every other, so no search
        // finds it by that.
        let (says, words) = match page.non_textual {
            true => (vec![Block::Para(vec![em(&page.text)])], String::new()),
            false => (markdown(&page.text), of_markdown(&page.text).text),
        };
        let mut part = self.part(&node, &document.uuid, |row| {
            row.author(display_author(self.row.get("author")))
                .words(words)
        })?;
        let class = msg_class(Provider::Pdf, &[PAGE_PART]);
        let order = OrderKey::position(page.number as usize);
        part.section = Some(Section::in_box(&uuid, class, says).at(order));
        Ok(part)
    }

    /// It sits in the folder of its first path, and is filed under that of
    /// every other, so that each folder lists what is in it.
    fn filings(&self, uuid: &str, at: &Lineage) -> Vec<FilingRow> {
        let others = self.at.paths[1..].iter().map(String::as_str);
        folders::filings(uuid, at, others, &|p| ids::folder(self.source_id, p))
    }

    fn warning(&self, uuid: &str, what: Problem) -> ProblemRow {
        ProblemRow::new(
            self.source_id,
            Stage::Render,
            Scope::Markdown(uuid),
            Some(uuid),
            Severity::Warning,
            what,
        )
    }

    fn front(&self, title: &str) -> Front {
        let row = self.row;
        let front = Front::new()
            .plain("provider", Provider::Pdf)
            .text("blake3", self.blake3())
            .name("name", title)
            .text_if("author", row.get("author"))
            .plain("page_count", row.get("page_count").unwrap_or_default())
            .text("pdf_type", row.get("pdf_type").unwrap_or_default())
            .text("source_path", self.at.paths[0].as_str());
        let front = match self.at.paths.len() {
            1 => front,
            copies => front.plain("copies", copies),
        };
        front
            .text_if("created_at", row.get("doc_created_at"))
            .text_if("modified_at", row.get("doc_modified_at"))
            .text_if("deleted_upstream_at", self.at.deleted_at.as_deref())
    }
}

/// The PDF's own title, else its file's name. A title that looks like a
/// path is a LaTeX or Word temp file's, and says less than the name.
fn display_title(title: Option<&str>, path: &str) -> String {
    match title.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) if !t.contains(['/', '\\']) => t.to_string(),
        _ => path.rsplit('/').next().unwrap_or(path).to_string(),
    }
}

/// The most of one author's name a page shows, well under what the
/// column holds.
const AUTHOR_MAX: usize = 120;

fn display_author(author: Option<&str>) -> Option<String> {
    let author = author.map(str::trim).filter(|s| !s.is_empty())?;
    match author.split_once(';') {
        Some((first, _)) if !first.trim().is_empty() => Some(format!("{} et al.", first.trim())),
        _ if author.chars().count() > AUTHOR_MAX => {
            let short: String = author.chars().take(AUTHOR_MAX - 1).collect();
            Some(format!("{short}…"))
        }
        _ => Some(author.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::organize::DOCUMENTS;
    use datalib_etl_render::section::join;

    fn row(columns: &[(&str, &str)]) -> Row {
        let made = DOCUMENTS
            .row("b3")
            .set("doc_created_at", "2024-01-15T10:30:00-08:00".to_string());
        let set = |row: Row, (column, value): &(&str, &str)| row.set(column, value.to_string());
        columns.iter().fold(made, set)
    }

    fn at(root: &str, paths: &[&str]) -> in_place::Found {
        in_place::Found {
            blake3: "b3".into(),
            paths: paths.iter().map(|p| p.to_string()).collect(),
            deleted_at: None,
            root: root.into(),
        }
    }

    fn nodes(row: &Row, paths: &[&str], pages: &[(u32, &str)]) -> Vec<NodeParts> {
        let page = |(number, text): &(u32, &str)| Page {
            number: *number,
            text: text.to_string(),
            non_textual: false,
        };
        let found = Found {
            source_id: "pdf",
            row,
            at: at("/corpus", paths),
        };
        let read = Converted {
            pages: pages.iter().map(page).collect(),
            absent: None,
        };
        found.nodes(Some(read)).unwrap()
    }

    /// A PDF's title is text; each page is markdown pdf-inspector wrote,
    /// so a tag or a fence one page leaves open ends with it.
    #[test]
    fn each_page_is_drawn_alone_and_the_title_is_text() {
        let core = "## Warp core\n\n<div style=\"display:none\">\n\n```\nphase += 0.5";
        let titled = row(&[("title", "<b>x<b> & co")]);
        let made = nodes(&titled, &["a.pdf"], &[(1, core), (2, "Make it so.")]);
        let title = made[0].section.as_ref().unwrap().md();
        assert_eq!(title, "# &lt;b&gt;x&lt;b&gt; &amp; co\n\n");
        let page = join(made[1].section.as_slice());
        assert!(page.contains("phase += 0.5\n```\n\n</div>"), "{page}");
        assert_eq!(made[1].row.preview, "Warp core phase += 0.5");
    }

    /// Every page has the document's one stamp, so pages sort by number.
    #[test]
    fn a_page_sits_in_its_document_and_its_folder_in_page_order() {
        let made = nodes(&row(&[]), &["Missions/a.pdf"], &[(2, "two"), (10, "ten")]);
        let missions = ids::folder("pdf", "Missions").uuid;
        assert_eq!(made[0].row.parent_uuid.as_ref(), Some(&missions));
        for page in &made[1..] {
            assert_eq!(page.row.parent_uuid.as_deref(), Some(made[0].uuid()));
            assert_eq!(page.document_uuid(), Some(made[0].uuid()));
            assert_eq!(page.row.place_uuid.as_ref(), Some(&missions));
            assert_eq!(page.row.touched_at, made[0].row.created_at);
        }
        assert!(made[1].row.sort_key < made[2].row.sort_key);
    }

    #[test]
    fn a_pdf_with_no_date_says_none() {
        let mut undated = DOCUMENTS.row("b3");
        let page = [(1, "one")];
        let made = nodes(&undated, &["a.pdf"], &page);
        assert!(made.iter().all(|n| n.row.created_at.is_none()));
        let modified = "2020-02-02T02:02:02+00:00";
        undated = undated.set("doc_modified_at", modified.to_string());
        let made = nodes(&undated, &["a.pdf"], &page);
        assert!(made
            .iter()
            .all(|n| n.row.created_at.as_deref() == Some(modified)));
    }

    /// Search would find the page and the document for the same words.
    #[test]
    fn a_documents_words_are_its_title_and_how_many_there_are() {
        let titled = row(&[("title", "Paper")]);
        let paths = ["a/b.pdf", "b.pdf", "c/b.pdf"];
        let made = nodes(&titled, &paths, &[(1, "Make it so.")]);
        assert_eq!(made[0].row.preview, "Paper (3 copies)");
    }

    /// Two copies in one folder file it there once, and one at the root
    /// files nothing.
    #[test]
    fn a_pdf_is_filed_under_the_folders_of_its_copies() {
        let paths = [
            "Missions/w.pdf",
            "Missions/x.pdf",
            "Reports/w.pdf",
            "Reports/x.pdf",
            "w.pdf",
        ];
        let made = nodes(&row(&[]), &paths, &[]);
        let filed: Vec<&str> = made[0]
            .filings
            .iter()
            .map(|f| f.under_uuid.as_str())
            .collect();
        assert_eq!(filed, [ids::folder("pdf", "Reports").uuid]);
    }

    /// A path alone would take the app nowhere.
    #[test]
    fn a_node_links_to_its_file() {
        let link = |root: &str| {
            let row = row(&[]);
            let found = Found {
                source_id: "pdf",
                row: &row,
                at: at(root, &["b.pdf"]),
            };
            found.nodes(None).unwrap()[0].row.source_url.clone()
        };
        assert_eq!(link("/corpus").unwrap(), "file:///corpus/b.pdf");
        let in_library = link("inputs/corpus").unwrap();
        assert_eq!(in_library, "datalib:file/inputs/corpus/b.pdf");
    }

    #[test]
    fn title_falls_back_to_filename_when_absent_or_pathlike() {
        assert_eq!(display_title(Some("Real Title"), "a/b.pdf"), "Real Title");
        for title in [None, Some("   "), Some("/tmp/x/final.tex")] {
            assert_eq!(display_title(title, "a/b.pdf"), "b.pdf");
        }
    }

    #[test]
    fn a_page_names_one_author_shortly() {
        let shown = |author| display_author(Some(author));
        let many = shown("Cheng Cui; Yubo Zhang; Ting Sun");
        assert_eq!(many.as_deref(), Some("Cheng Cui et al."));
        // One person, not two.
        assert_eq!(shown("Lo, Kyle").as_deref(), Some("Lo, Kyle"));
        assert_eq!(shown("   "), None);
        let long = shown(&"日".repeat(400)).unwrap();
        assert!(long.chars().count() <= AUTHOR_MAX && long.ends_with('…'));
    }
}
