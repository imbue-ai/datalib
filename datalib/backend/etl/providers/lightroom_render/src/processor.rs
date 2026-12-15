//! The render step for the lightroom source: one document per photo or
//! video, with no file on disk. The `photos` applet draws it from the
//! `source_photos` row the document carries
//! (`lightroom/INGEST.md` § "Rendering").

use std::path::Path;

use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use datalib_etl::pin::Pin;
use datalib_etl::processor::PlanContext;
use datalib_etl_lightroom_config::LightroomRenderConfig;
use datalib_etl_photo_common::pass::{self, PagePhoto, Rendered};
use datalib_etl_render::pages::block_on;
use datalib_etl_render::processor::{
    plan_source_render, Containers, ReadScope, RenderCtx, RenderProcessor, SourceRender,
};
use datalib_schema::problems::{Outcome, Problem, ProblemRow, Scope, Stage};
use datalib_schema::providers::Provider;
use datalib_time::NamedZone;
use sqlx::SqlitePool;

use crate::photo::{self, Context as PhotoContext, RENDER_VERSION, SOURCE};
use crate::read;
use crate::tree;

/// The render unit the folders, keywords and collections are emitted
/// under, read from their tables whole. Each photo is a render unit of
/// its own, keyed by its `id_global` (`lightroom/INGEST.md` §
/// "Rendering").
const CONTAINERS: &str = "containers";

pub fn plan_render(
    ctx: PlanContext,
    config: LightroomRenderConfig,
) -> Result<Vec<Box<dyn RenderProcessor>>> {
    if let Some(name) = &config.capture_time_zone {
        NamedZone::get(name)
            .ok_or_else(|| anyhow!("capture_time_zone {name:?} is not a time zone name"))?;
    }
    Ok(plan_source_render(
        ctx,
        config.common.raw_path(),
        LightroomRender {
            capture_time_zone: config.capture_time_zone,
            catalog_path: config.catalog_path,
        },
    ))
}

struct LightroomRender {
    capture_time_zone: Option<String>,
    catalog_path: Option<String>,
}

#[async_trait]
impl SourceRender for LightroomRender {
    const PROVIDER: &'static str = "lightroom";

    fn render_version(&self) -> u32 {
        RENDER_VERSION
    }

    fn render_params(&self) -> serde_json::Value {
        serde_json::json!({
            "capture_time_zone": self.capture_time_zone,
            "catalog_path": self.catalog_path,
        })
    }

    async fn run(&self, raw_path: &Path, ctx: &RenderCtx<'_>) -> Result<String> {
        let db = datalib_etl::raw_layout::entities_db(raw_path);
        if !db.exists() {
            anyhow::bail!(
                "lightroom mirror not found at {} — run the download step first",
                db.display()
            );
        }
        let Some(reader) = block_on(datalib_etl::doltlite_raw::open_reader(&db, ctx.raw_pin))
            .with_context(|| format!("open the lightroom mirror {}", db.display()))?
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
            "photos={} gone={}{}",
            done.photos,
            done.gone,
            if done.every {
                ""
            } else {
                " (the ones that changed)"
            }
        ))
    }
}

impl LightroomRender {
    fn pass(&self, pool: &SqlitePool, pin: &Pin, ctx: &RenderCtx<'_>) -> Result<Rendered> {
        let mut catalog = block_on(read::load_catalog(pool))?;
        let zone = self.capture_time_zone.as_deref().and_then(NamedZone::get);
        let catalog_path = self.catalog_path.clone().or(catalog.catalog_path.clone());
        let name = catalog_name(catalog_path.as_deref());
        ctx.emit_containers(
            &Containers {
                render_unit_key: CONTAINERS,
                reads: &catalog.container_tables(),
                provider: Provider::Lightroom,
                source_label: SOURCE.label,
                render_version: RENDER_VERSION,
            },
            || Ok(tree::containers(ctx.name, &catalog.containers, name)),
        )?;
        let changed = block_on(read::changed_images(pool, ctx.raw_cursor, pin.commit()))?;
        let photo_ctx = PhotoContext {
            source_id: ctx.name,
            catalog: catalog_path.as_deref(),
            zone: zone.as_ref(),
        };
        let done = pass::run(ctx, pool, read::IMAGE_KEY, changed.as_ref(), |ids| {
            block_on(read::load_page(pool, &mut catalog, ids))?;
            Ok(catalog
                .images
                .values()
                .map(|image| {
                    let built = photo::build(image, &photo_ctx);
                    let tree = tree::of(ctx.name, image, name);
                    PagePhoto::Built {
                        key: image.id_global.clone(),
                        doc: Box::new(datalib_etl_photo_common::document(
                            built,
                            tree.own,
                            tree.filings,
                            &image.id_global,
                            RENDER_VERSION,
                        )),
                        inputs: image.inputs.clone(),
                    }
                })
                .collect())
        })?;
        ctx.report_entity_problems(
            &ReadScope::Whole(vec!["Adobe_AdditionalMetadata"]),
            &xmp_problems(ctx.name, catalog.xmp_mirrored, catalog.any_image),
        )?;
        // A store an older build rendered holds one row on this table
        // counting the photos read as UTC, which each photo now says on
        // its own; a full walk clears it.
        if done.every {
            ctx.report_entity_problems(&ReadScope::Whole(vec!["Adobe_images"]), &[])?;
        }
        Ok(done)
    }
}

/// The catalog file's name without its folder or `.lrcat`.
fn catalog_name(path: Option<&str>) -> Option<&str> {
    let file = path?.rsplit(['/', '\\']).next()?;
    Some(file.strip_suffix(".lrcat").unwrap_or(file)).filter(|n| !n.is_empty())
}

/// A source mirrored with `skip_xmp` has no titles and, for most photos,
/// no recorded time zone. Said once, on the table, and cleared by the run
/// that finds the packets again.
fn xmp_problems(source_id: &str, xmp_mirrored: bool, any_image: bool) -> Vec<ProblemRow> {
    if xmp_mirrored || !any_image {
        return Vec::new();
    }
    vec![ProblemRow::new(
        source_id,
        Stage::Parse,
        Scope::Entity("Adobe_AdditionalMetadata:xmp"),
        None,
        Outcome::Nulled,
        Problem::lossy_explained(
            "skip_xmp",
            Some("xmp".to_string()),
            "the mirror leaves out each photo's XMP (`skip_xmp`), which is the only place \
             Lightroom keeps a title and the time zone a photo was taken in",
        ),
        Some(RENDER_VERSION),
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `skip_xmp` warning names both things the source goes without;
    /// cut at 80 characters it stopped before either.
    #[test]
    fn the_skip_xmp_warning_is_kept_whole() {
        assert!(xmp_problems("lightroom", false, false).is_empty());
        assert!(xmp_problems("lightroom", true, true).is_empty());
        let rows = xmp_problems("lightroom", false, true);
        assert_eq!(rows.len(), 1);
        assert!(
            rows[0]
                .sample
                .ends_with("the time zone a photo was taken in"),
            "{}",
            rows[0].sample
        );
        assert_eq!(rows[0].rule.as_deref(), Some("skip_xmp"));
    }
}
