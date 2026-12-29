//! `datalib-step index-text`: what the search index draws of each document,
//! by the call the keyword and embed passes make
//! (`IndexedMarkdownStore::index_docs`), so what it prints is what is
//! indexed: each document's context (its title and the places above it),
//! then its sections; with `--chunks`, what the model embeds; with
//! `--json`, one JSON object per document, for a program to read: a
//! document can quote this command's own output, headers and all.
//! Read-only; for a person, an agent, `scripts/filter_eval.py`, and the
//! goldens that watch the index text for drift.

use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};
use datalib_etl_render::indexed_markdown::{blocking, IndexedMarkdownStore};
use datalib_obs::status_line;
use datalib_search_index::chunk::TokenEnds;
use datalib_search_index::Names;
use serde_json::json;

/// Documents drawn together, as the keyword pass batches them.
const BATCH: usize = 200;

pub struct Ask<'a> {
    pub source: Option<&'a str>,
    pub document: Option<&'a str>,
    pub at: Option<&'a str>,
    pub chunks: bool,
    pub json: bool,
}

pub fn run_cli(root: &Path, ask: &Ask<'_>) -> i32 {
    let stdout = std::io::stdout();
    let written = if ask.chunks {
        tokenizer().and_then(|t| {
            let ends = |text: &str| t.ends(text);
            write(root, ask, Some(&ends), &mut stdout.lock())
        })
    } else {
        write(root, ask, None, &mut stdout.lock())
    };
    match written {
        Ok(()) => 0,
        Err(e) => {
            status_line!("error: index-text: {e:#}");
            1
        }
    }
}

/// The model's tokenizer, which cuts the chunks, from the models folder.
/// Read-only: it fetches nothing.
fn tokenizer() -> Result<datalib_embedder::Tokenizer> {
    let model = crate::search_index::model_file(&datalib_embedding_models::models_dir()?);
    anyhow::ensure!(
        model.is_file(),
        "{} is missing; `datalib-step pull-models` puts it in place",
        model.display()
    );
    datalib_embedder::Tokenizer::open(&model)
}

/// What the index draws of each document; with `--chunks`, its chunks as
/// `ends` (the model's tokenizer) cuts them.
pub fn write(
    root: &Path,
    ask: &Ask<'_>,
    ends: Option<TokenEnds<'_>>,
    out: &mut impl Write,
) -> Result<()> {
    let sources = match ask.source {
        Some(s) => vec![s.to_string()],
        None => sources(root)?,
    };
    for source in &sources {
        let render_root = datalib_etl::layout::render_markdown_root(root, source);
        let Some(store) = IndexedMarkdownStore::open_for_reading(&render_root, ask.at)
            .with_context(|| format!("open {source}'s render store"))?
        else {
            continue;
        };
        let store = store.drawn_with(names_indexed(root, source)?);
        let written = write_source(&store, source, ask, ends, out);
        store.close();
        written?;
    }
    Ok(())
}

fn write_source(
    store: &IndexedMarkdownStore,
    source: &str,
    ask: &Ask<'_>,
    ends: Option<TokenEnds<'_>>,
    out: &mut impl Write,
) -> Result<()> {
    let uuids: Vec<String> = match ask.document {
        Some(d) => vec![d.to_string()],
        None => store
            .document_rows()?
            .into_iter()
            .map(|r| r.document_uuid)
            .collect(),
    };
    for batch in uuids.chunks(BATCH) {
        for doc in store.index_docs(source, batch)? {
            if ask.json {
                let sections: Vec<_> = doc
                    .sections
                    .iter()
                    .map(|s| json!({"uuid": s.uuid, "text": s.text}))
                    .collect();
                let line = json!({
                    "source_id": source,
                    "document_uuid": doc.document_uuid,
                    "title": doc.title,
                    "context": doc.context,
                    "sections": sections,
                });
                writeln!(out, "{line}")?;
                continue;
            }
            writeln!(out, "=== {source} {} {}", doc.document_uuid, doc.title)?;
            if let Some(ends) = ends.filter(|_| ask.chunks) {
                for (n, p) in doc.prompted(ends)?.iter().enumerate() {
                    writeln!(out, "--- chunk {n} {}\n{}", p.hash, p.prompt)?;
                }
            } else {
                writeln!(out, "--- context\n{}", doc.context)?;
                for s in &doc.sections {
                    writeln!(out, "--- {}", s.uuid.as_deref().unwrap_or("-"))?;
                    out.write_all(s.text.as_bytes())?;
                }
            }
        }
    }
    Ok(())
}

/// The names the index's step last drew `source` with.
fn names_indexed(root: &Path, source: &str) -> Result<Names> {
    blocking(async {
        let index = datalib_unified_grid_and_search_index::search_index::open(root).await?;
        let Some(index) = index else {
            return Ok(Names::default());
        };
        let names = index.names(source).await;
        index.close().await;
        names
    })
}

/// Every group under the root with a render store, in order.
fn sources(root: &Path) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(root).with_context(|| format!("read {}", root.display()))? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        let rendered = datalib_etl::layout::render_markdown_root(root, &name);
        if datalib_etl_render::indexed_markdown::path_for(&rendered).is_file() {
            out.push(name);
        }
    }
    out.sort();
    Ok(out)
}
