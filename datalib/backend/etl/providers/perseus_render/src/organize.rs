//! The work's files as nodes: each edition, chapter and section, and which
//! sentences of two editions say the same.

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl_organize::{text, Function, Output, Reader, Row, Source, Table, Units};
use datalib_etl_perseus::ingest::schema_raw::PERSEUS_FILES;
use datalib_etl_render::processor::NodeName;

use crate::ids;
use crate::nodes::{Beside, Chapter, Passage};
use crate::render::align::{Aligner, Group};
use crate::tei::{self, Edition, CTS};
use crate::{nodes, RENDER_VERSION};

/// By its name, which has an index.
static FILES: Table = Table {
    name: PERSEUS_FILES,
    key: "name",
    columns: &[text("blake3")],
};
/// What each edition is called, by [`CTS`]` <edition>`.
static TITLES: Table = Table {
    name: "organize_titles",
    key: "id",
    columns: &[text("title")],
};
/// Each section's text, by `<file>:<book>.<chapter>.<section>`; its chapter
/// is that but for the section.
static PASSAGES: Table = Table {
    name: "organize_passages",
    key: "id",
    columns: &[
        text("book").indexed(),
        text("chapter").indexed(),
        text("text"),
    ],
};
/// The sentences of a passage beside those of the same one in another
/// edition, by the passage's key and ` <the other edition>`: a JSON list of
/// pairs of lists of positions.
static ALIGNED: Table = Table {
    name: "organize_aligned",
    key: "id",
    columns: &[text("groups")],
};

static FUNCTIONS: &[Function] = &[
    Function::new("titles", Units::Rows(&FILES)).writes(&TITLES),
    Function::new("passages", Units::Rows(&FILES)).writes(&PASSAGES),
    Function::new("aligned", Units::Rows(&PASSAGES)).writes(&ALIGNED),
    Function::new("work", Units::One("work")),
    Function::new("edition", Units::Rows(&FILES)),
    Function::new("book", Units::Values(&PASSAGES, "book")),
    Function::new("section", Units::Rows(&PASSAGES)),
    Function::new("chapter", Units::Values(&PASSAGES, "chapter")),
];

pub struct Perseus {
    source_id: String,
    /// The editions whose sentences are aligned, each pair once.
    pairs: Vec<(String, String)>,
    aligner: Aligner,
}

#[async_trait]
impl Source for Perseus {
    fn id(&self) -> &str {
        &self.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn params(&self) -> String {
        serde_json::json!({ "alignment_pairs": self.pairs }).to_string()
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![&FILES]
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> Result<Output> {
        match name {
            "titles" => titles(unit, read).await,
            "passages" => passages(unit, read).await,
            "aligned" => self.aligned(unit, read).await,
            "work" => self.work(read).await,
            "edition" => self.edition(unit, read).await,
            "book" => Ok(Output::nodes([nodes::book(&self.source_id, unit)?])),
            "section" => self.section(unit, read).await,
            "chapter" => self.chapter(unit, read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
    fn nodes_of_record(&self, table: &str, record: &str) -> Vec<NodeName> {
        if table != FILES.name {
            return Vec::new();
        }
        let edition = Edition::of_file(record).map(|e| ids::edition(&self.source_id, e.id).into());
        let work = ids::work(&self.source_id).into();
        edition.into_iter().chain([work]).collect()
    }
}

async fn bytes_of(file: &str, read: &Reader) -> Result<std::sync::Arc<Vec<u8>>> {
    let row = read.get(&FILES, file).await?;
    let blake3 = row.as_ref().and_then(|row| row.get("blake3"));
    let blake3 = blake3.with_context(|| format!("{file} has no bytes"))?;
    let bytes = read.bytes(blake3).await?;
    bytes.with_context(|| format!("the blob store does not hold {file}"))
}

async fn titles(file: &str, read: &Reader) -> Result<Output> {
    if file != CTS {
        return Ok(Output::default());
    }
    let titles = tei::titles(&bytes_of(file, read).await?);
    let titles = titles.with_context(|| format!("read {file}"))?.into_iter();
    let row =
        |(edition, title): (String, String)| TITLES.row(title_key(&edition)).set("title", title);
    Ok(Output::rows(titles.map(row)))
}

fn title_key(edition: &str) -> String {
    format!("{CTS} {edition}")
}

/// What `edition` is called, by [`CTS`] where that names it.
async fn title_of(edition: Edition<'_>, read: &Reader) -> Result<String> {
    let row = read.get(&TITLES, &title_key(edition.id)).await?;
    let title = row.as_ref().and_then(|row| row.get("title"));
    Ok(title.unwrap_or(edition.short()).to_string())
}

async fn passages(file: &str, read: &Reader) -> Result<Output> {
    if Edition::of_file(file).is_none() {
        return Ok(Output::default());
    }
    let passages = tei::passages(&bytes_of(file, read).await?);
    let passages = passages
        .with_context(|| format!("read {file}"))?
        .into_iter();
    Ok(Output::rows(passages.map(
        |((book, chapter, section), text)| {
            let chapter = format!("{file}:{book}.{chapter}");
            PASSAGES
                .row(format!("{chapter}.{section}"))
                .set("book", book)
                .set("chapter", chapter)
                .set("text", text)
        },
    )))
}

fn text_in(row: &Row) -> &str {
    row.get("text").unwrap_or_default()
}

impl Perseus {
    pub fn new(source_id: String, pairs: &[[String; 2]]) -> Self {
        let mut each: Vec<(String, String)> = Vec::new();
        for [a, b] in pairs {
            let same = |(x, y): &(String, String)| (x == a && y == b) || (x == b && y == a);
            if !each.iter().any(same) {
                each.push((a.clone(), b.clone()));
            }
        }
        Perseus {
            source_id,
            pairs: each,
            aligner: Aligner::default(),
        }
    }

    /// The editions `edition` is aligned with, and whether it is the first
    /// of the pair.
    fn beside<'a>(&'a self, edition: &'a str) -> impl Iterator<Item = (&'a str, bool)> {
        self.pairs.iter().filter_map(move |(a, b)| match edition {
            e if e == a => Some((b.as_str(), true)),
            e if e == b => Some((a.as_str(), false)),
            _ => None,
        })
    }

    async fn aligned(&self, unit: &str, read: &Reader) -> Result<Output> {
        let at = Passage::parse(unit)?;
        let others = self.beside(at.chapter.edition.id);
        let others: Vec<&str> = others.filter_map(|(o, first)| first.then_some(o)).collect();
        if others.is_empty() {
            return Ok(Output::default());
        }
        let own = read.get(&PASSAGES, unit).await?;
        let own = own.context("it is a unit")?;
        let mut rows = Vec::new();
        for other in others {
            let Some(theirs) = read.get(&PASSAGES, &at.in_edition(other)).await? else {
                continue;
            };
            let lang = at.chapter.edition.lang();
            let other_lang = Edition { id: other }.lang();
            let groups = self
                .aligner
                .align((lang, text_in(&own)), (other_lang, text_in(&theirs)))?;
            let row = ALIGNED.row(format!("{unit} {other}"));
            rows.push(row.set("groups", serde_json::to_string(&groups)?));
        }
        Ok(Output::rows(rows))
    }

    async fn work(&self, read: &Reader) -> Result<Output> {
        let files = read.whole(&FILES).await?;
        let is_there = files.iter().any(|f| Edition::of_file(f.key()).is_some());
        let work = is_there.then(|| nodes::work(&self.source_id));
        Ok(Output::nodes(work.transpose()?))
    }

    async fn edition(&self, unit: &str, read: &Reader) -> Result<Output> {
        let Some(edition) = Edition::of_file(unit) else {
            return Ok(Output::default());
        };
        let title = title_of(edition, read).await?;
        let node = nodes::edition(&self.source_id, edition, title)?;
        Ok(Output::nodes([node]))
    }

    async fn section(&self, unit: &str, read: &Reader) -> Result<Output> {
        let at = Passage::parse(unit)?;
        let own = read.get(&PASSAGES, unit).await?;
        let own = own.context("it is a unit")?;
        let mut beside = Vec::new();
        for (other, first) in self.beside(at.chapter.edition.id) {
            let aligned = match first {
                true => format!("{unit} {other}"),
                false => format!("{} {}", at.in_edition(other), at.chapter.edition.id),
            };
            let row = read.get(&ALIGNED, &aligned).await?;
            let groups = row.as_ref().and_then(|row| row.get("groups"));
            let mut groups: Vec<Group> = serde_json::from_str(groups.unwrap_or("[]"))?;
            if !first {
                groups.iter_mut().for_each(|(a, b)| std::mem::swap(a, b));
            }
            beside.push(Beside { other, groups });
        }
        let nodes = nodes::section(&self.source_id, at, text_in(&own), &beside)?;
        Ok(Output::nodes(nodes))
    }

    async fn chapter(&self, unit: &str, read: &Reader) -> Result<Output> {
        let at = Chapter::parse(unit)?;
        let title = title_of(at.edition, read).await?;
        let mut beside = Vec::new();
        for (other, _) in self.beside(at.edition.id) {
            let theirs = read
                .list(&PASSAGES, "chapter", &at.in_edition(other))
                .await?;
            beside.extend((!theirs.is_empty()).then_some(other));
        }
        let own = read.list(&PASSAGES, "chapter", unit).await?;
        let first = own.iter().min_by_key(|row| nodes::section_of(row.key()));
        let opens = first.map(text_in).unwrap_or_default();
        let node = nodes::chapter(&self.source_id, at, &title, opens, &beside)?;
        Ok(Output::nodes([node]))
    }
}
