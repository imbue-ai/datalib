//! The render step for the apple_photos source: one document per photo
//! or video, with no file on disk. The `photos` applet draws it from the
//! `source_photos` row the document carries
//! (`apple_photos/INGEST.md` § "Rendering").

use std::path::Path;

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::processor::PlanContext;
use datalib_etl_apple_photos_config::{bundle_path, ApplePhotosRenderConfig};
use datalib_etl_render::grid_index::RenderedNode;
use datalib_etl_render::inputs::{Input, RenderUnit};
use datalib_etl_render::processor::{
    plan_source_render, ReadScope, RenderCtx, RenderProcessor, SourceRender,
};
use datalib_photo_schema::OffsetFrom;
use datalib_schema::providers::Provider;

use crate::photo::{self, Context as PhotoContext, RENDER_VERSION, SOURCE};
use crate::read::{self, Library};
use crate::tree;

/// Every photo and every container is filed under one render unit, read
/// from whole tables: a sync where the library did not change costs one
/// lookup, and one where it did renders every photo and container again.
const RENDER_UNIT: &str = "library";

pub fn plan_render(
    ctx: PlanContext,
    config: ApplePhotosRenderConfig,
) -> Result<Vec<Box<dyn RenderProcessor>>> {
    let library = config
        .library_path
        .as_deref()
        .map(|p| bundle_path(Path::new(p)).display().to_string());
    Ok(plan_source_render(
        ctx,
        config.common.raw_path(),
        ApplePhotosRender { library },
    ))
}

struct ApplePhotosRender {
    /// The `.photoslibrary` bundle, `~` expanded.
    library: Option<String>,
}

#[async_trait]
impl SourceRender for ApplePhotosRender {
    const PROVIDER: &'static str = "apple_photos";

    fn render_version(&self) -> u32 {
        RENDER_VERSION
    }

    fn render_params(&self) -> serde_json::Value {
        serde_json::json!({ "library_path": self.library })
    }

    async fn run(&self, raw_path: &Path, ctx: &RenderCtx<'_>) -> Result<String> {
        let range = ctx.raw_range();
        if let (Some(pin), false) = (range.pin, range.is_stale(RENDER_UNIT)) {
            ctx.consumed(pin);
            return Ok(format!("up to date at {pin}"));
        }
        let Some((head, lib)) = load(raw_path, range.pin)? else {
            return Ok("nothing mirrored yet".to_string());
        };
        let name = tree::library_name(self.library.as_deref());
        for node in tree::containers(ctx.name, &lib, name) {
            ctx.emit_node(RenderedNode::new(
                node,
                Provider::ApplePhotos,
                SOURCE.label,
                RENDER_UNIT,
                RENDER_VERSION,
            ))?;
        }
        let photo_ctx = PhotoContext {
            source_id: ctx.name,
            library: self.library.as_deref(),
        };
        let mut read_as_utc = 0usize;
        for asset in lib.assets.values() {
            let built = photo::build(asset, &lib, &photo_ctx);
            if built.photo.offset_from == Some(OffsetFrom::AssumedUtc) {
                read_as_utc += 1;
            }
            let tree = tree::of(ctx.name, asset, &lib);
            ctx.emit_doc(datalib_etl_photo_common::document(
                built,
                tree.own,
                tree.filings,
                RENDER_UNIT,
                RENDER_VERSION,
            ))?;
            ctx.progress.inc(1);
        }
        ctx.report_entity_problems(
            &ReadScope::Whole(vec!["ZADDITIONALASSETATTRIBUTES"]),
            &datalib_etl_photo_common::problems::assumed_utc(
                ctx.name,
                "ZADDITIONALASSETATTRIBUTES:ZTIMEZONEOFFSET",
                " in the library",
                read_as_utc,
                RENDER_VERSION,
            ),
        )?;
        let inputs: Vec<Input> = read::TABLES
            .iter()
            .copied()
            .chain(lib.joins.names())
            .map(Input::whole_table)
            .collect();
        ctx.finish(
            &[RenderUnit {
                key: RENDER_UNIT.to_string(),
                inputs,
            }],
            Some(&head),
        )?;
        Ok(format!(
            "photos={} in_trash_not_shown={}",
            lib.assets.len(),
            lib.in_trash
        ))
    }
}

/// The mirror at the commit the render driver pinned, else HEAD; `None`
/// before anything is committed.
fn load(raw_path: &Path, pin: Option<&str>) -> Result<Option<(String, Library)>> {
    let db = datalib_etl::raw_layout::entities_db(raw_path);
    if !db.exists() {
        anyhow::bail!(
            "apple_photos mirror not found at {} — run the download step first",
            db.display()
        );
    }
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async move {
            let Some(reader) = datalib_etl::doltlite_raw::open_reader(&db, pin)
                .await
                .with_context(|| format!("open the apple_photos mirror {}", db.display()))?
            else {
                return Ok(None);
            };
            let lib = read::load(reader.pool()).await;
            let head = reader.pin().commit().to_string();
            reader.close().await;
            Ok(Some((head, lib?)))
        })
    })
}
