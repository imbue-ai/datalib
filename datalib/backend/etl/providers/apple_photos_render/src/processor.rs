//! The render step for the apple_photos source: one document per photo
//! or video, with no file on disk. The `photos` applet draws it from the
//! `source_photos` row the document carries
//! (`apple_photos/INGEST.md` § "Rendering").

use std::path::Path;

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::pin::Pin;
use datalib_etl::processor::PlanContext;
use datalib_etl_apple_photos_config::{bundle_path, ApplePhotosRenderConfig};
use datalib_etl_photo_common::pass::{self, PagePhoto, Rendered};
use datalib_etl_render::pages::block_on;
use datalib_etl_render::processor::{
    plan_source_render, Containers, ReadScope, RenderCtx, RenderProcessor, SourceRender,
};
use datalib_schema::providers::Provider;
use sqlx::SqlitePool;

use crate::photo::{self, Context as PhotoContext, RENDER_VERSION, SOURCE};
use crate::read;
use crate::tree;

/// The render unit the albums, keywords and people are emitted under,
/// read from their tables whole. Each photo is a render unit of its own,
/// keyed by its `ZUUID` (`apple_photos/INGEST.md` § "Rendering").
const CONTAINERS: &str = "containers";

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
        let db = datalib_etl::raw_layout::entities_db(raw_path);
        if !db.exists() {
            anyhow::bail!(
                "apple_photos mirror not found at {} — run the download step first",
                db.display()
            );
        }
        let Some(reader) = block_on(datalib_etl::doltlite_raw::open_reader(&db, ctx.raw_pin))
            .with_context(|| format!("open the apple_photos mirror {}", db.display()))?
        else {
            return Ok("nothing mirrored yet".to_string());
        };
        let head = reader.pin().commit().to_string();
        let done = self.pass(reader.pool(), reader.pin(), ctx);
        // Closed, not dropped, on the error path too: the next open of this
        // store is a second connection until this one is actually gone.
        block_on(reader.close());
        let done = done?;
        ctx.consumed(&head);
        Ok(format!(
            "photos={} in_trash_not_shown={} gone={}{}",
            done.photos,
            done.excluded,
            done.gone,
            if done.every {
                ""
            } else {
                " (the ones that changed)"
            }
        ))
    }
}

impl ApplePhotosRender {
    fn pass(&self, pool: &SqlitePool, pin: &Pin, ctx: &RenderCtx<'_>) -> Result<Rendered> {
        let mut lib = block_on(read::load_library(pool))?;
        let name = tree::library_name(self.library.as_deref());
        ctx.emit_containers(
            &Containers {
                render_unit_key: CONTAINERS,
                reads: &lib.container_tables(),
                provider: Provider::ApplePhotos,
                source_label: SOURCE.label,
                render_version: RENDER_VERSION,
            },
            || Ok(tree::containers(ctx.name, &lib, name)),
        )?;
        let changed = block_on(read::changed_assets(
            pool,
            &lib,
            ctx.raw_cursor,
            pin.commit(),
        ))?;
        let photo_ctx = PhotoContext {
            source_id: ctx.name,
            library: self.library.as_deref(),
        };
        let done = pass::run(ctx, pool, read::ASSET_KEY, changed.as_ref(), |uuids| {
            block_on(read::load_page(pool, &mut lib, uuids))?;
            let trashed = lib
                .in_trash
                .iter()
                .map(|uuid| PagePhoto::Excluded { key: uuid.clone() });
            let shown = lib.assets.values().map(|asset| {
                let built = photo::build(asset, &lib, &photo_ctx);
                let tree = tree::of(ctx.name, asset, &lib);
                PagePhoto::Built {
                    key: asset.uuid.clone(),
                    doc: Box::new(datalib_etl_photo_common::document(
                        built,
                        tree.own,
                        tree.filings,
                        &asset.uuid,
                        RENDER_VERSION,
                    )),
                    inputs: asset.inputs.clone(),
                }
            });
            Ok(trashed.chain(shown).collect())
        })?;
        // A store an older build rendered holds one row on this table
        // counting the photos read as UTC, which each photo now says on
        // its own; a full walk clears it.
        if done.every {
            ctx.report_entity_problems(&ReadScope::Whole(vec!["ZADDITIONALASSETATTRIBUTES"]), &[])?;
        }
        Ok(done)
    }
}
