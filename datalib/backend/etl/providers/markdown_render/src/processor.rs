//! The render step for the markdown source: its planner and the
//! [`RenderProcessor`] it plans.

use std::path::Path;

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::processor::PlanContext;
use datalib_etl_files::file_checkpoint::INGESTED_FILES_TABLE;
use datalib_etl_markdown::ingest::CHECKPOINT_SCOPE;
use datalib_etl_markdown_config::MarkdownRenderConfig;
use datalib_etl_render::inputs::RenderUnit;
use datalib_etl_render::processor::{
    plan_source_render, Containers, NodeName, RenderCtx, RenderProcessor, SourceRender,
};

use crate::render::headings::NoteKey;
use crate::render::{self, note};

pub fn plan_render(
    ctx: PlanContext,
    config: MarkdownRenderConfig,
) -> Result<Vec<Box<dyn RenderProcessor>>> {
    Ok(plan_source_render(
        ctx,
        config.common.raw_path(),
        MarkdownRender,
    ))
}

struct MarkdownRender;

#[async_trait]
impl SourceRender for MarkdownRender {
    const PROVIDER: &'static str = "markdown";

    fn render_version(&self) -> u32 {
        render::RENDER_VERSION
    }

    fn nodes_of_record(&self, source_id: &str, table: &str, id: &str) -> Vec<NodeName> {
        // A path the download could not read, or read only in part, is
        // under the cursor's table rather than the store's own.
        let path = match table {
            "files" => Some(id),
            INGESTED_FILES_TABLE => id
                .strip_prefix(CHECKPOINT_SCOPE)
                .and_then(|rest| rest.strip_prefix(':')),
            _ => None,
        };
        let Some(path) = path else {
            return Vec::new();
        };
        let mut names = vec![
            note::note_id(source_id, NoteKey::Path(path)).into(),
            NodeName::Upstream(note::ENTITY_KIND_NOTE, path.to_string()),
        ];
        names.extend(datalib_etl_render::folders::above_file(path, &|p| {
            note::folder_id(source_id, p)
        }));
        names
    }

    async fn run(&self, raw_path: &Path, ctx: &RenderCtx<'_>) -> Result<String> {
        // `None`, not an empty folder: a store that could not be read must
        // stop the pass rather than look like one that lost every note.
        let Some(loaded) = render::load(raw_path, ctx.name, ctx.raw_range())
            .await
            .context("markdown load notes")?
        else {
            return Ok("skipped=store-unreadable".to_string());
        };
        ctx.declare_empty(loaded.gone.iter().map(String::as_str))?;
        ctx.emit_containers(
            &Containers {
                render_unit_key: render::FOLDERS_RENDER_UNIT,
                reads: render::FOLDERS_READ,
                provider: note::PROVIDER,
                source_label: note::SOURCE_LABEL,
                render_version: render::RENDER_VERSION,
            },
            || Ok(note::folder_nodes(ctx.name, &loaded.note_paths)),
        )?;
        let (scan_id, root) = match &loaded.scan {
            Some((id, root)) => (Some(id.as_str()), Some(root.as_path())),
            None => (None, None),
        };
        ctx.progress.set_length(Some(loaded.notes.len() as u64));
        let mut units = Vec::with_capacity(loaded.notes.len());
        for n in &loaded.notes {
            ctx.progress.inc(1);
            ctx.emit_doc(note::render_note(ctx.name, n, root, &loaded.vault))
                .with_context(|| format!("store the document for {}", n.id))?;
            units.push(RenderUnit {
                key: n.id.clone(),
                inputs: render::inputs_of(n, scan_id),
            });
        }
        let rendered = units.len();
        ctx.finish(&units, loaded.head.as_deref())?;
        Ok(format!("rendered={rendered} gone={}", loaded.gone.len()))
    }
}
