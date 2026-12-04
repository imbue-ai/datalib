//! The render step for the lightroom source: one document per photo or
//! video, with no file on disk. The `photos` applet draws it from the
//! `source_photos` row the document carries
//! (`lightroom/INGEST.md` § "Rendering").

use std::path::Path;

use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use datalib_etl::processor::PlanContext;
use datalib_etl_lightroom_config::LightroomRenderConfig;
use datalib_etl_render::grid_index::{RenderedDocument, RenderedNode};
use datalib_etl_render::inputs::Input;
use datalib_etl_render::processor::{
    plan_source_render, ReadScope, RenderCtx, RenderProcessor, SourceRender,
};
use datalib_photo_schema::OffsetFrom;
use datalib_schema::problems::{Outcome, Problem, ProblemRow, Scope, Severity, Stage};
use datalib_schema::providers::Provider;
use datalib_time::NamedZone;

use crate::photo::{self, Context as PhotoContext, RENDER_VERSION, SOURCE_LABEL};
use crate::read::{self, Catalog};
use crate::tree;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::grid_rows::GridRow;

/// Every photo and every container is filed under one render unit, read
/// from whole tables: a sync where the catalog did not change costs one
/// lookup, and one where it did renders every photo and container again.
const RENDER_UNIT: &str = "catalog";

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
        let range = ctx.raw_range();
        if let (Some(pin), false) = (range.pin, range.is_stale(RENDER_UNIT)) {
            ctx.consumed(pin);
            return Ok(format!("up to date at {pin}"));
        }
        let Some((head, catalog)) = load(raw_path, range.pin)? else {
            return Ok("nothing mirrored yet".to_string());
        };
        let zone = self.capture_time_zone.as_deref().and_then(NamedZone::get);
        let catalog_path = self
            .catalog_path
            .as_deref()
            .or(catalog.catalog_path.as_deref());
        let name = catalog_name(catalog_path);
        for node in tree::containers(ctx.name, &catalog.containers, name) {
            ctx.emit_node(RenderedNode::new(
                node,
                Provider::Lightroom,
                SOURCE_LABEL,
                RENDER_UNIT,
                RENDER_VERSION,
            ))?;
        }
        let mut emitted = 0usize;
        let mut read_as_utc = 0usize;
        for image in catalog.images.values() {
            let built = photo::build(
                image,
                &PhotoContext {
                    source_id: ctx.name,
                    catalog: catalog_path,
                    zone: zone.as_ref(),
                },
            );
            if built.photo.offset_from == Some(OffsetFrom::AssumedUtc) {
                read_as_utc += 1;
            }
            let tree = tree::of(ctx.name, image, name);
            let row = built.row.map(|r| GridRow {
                parent_uuid: tree.photo.parent_uuid.clone(),
                read_uuid: tree.photo.read_uuid.clone(),
                place_uuid: tree.photo.place_uuid.clone(),
                ..r
            });
            // The photo's node is its row: of the row's kind, by its name.
            let own = match &row {
                Some(r) => DataNodeRow {
                    kind: r.kind.clone(),
                    name: r.name.clone(),
                    ..tree.own
                },
                None => tree.own,
            };
            ctx.emit_doc(RenderedDocument {
                text_hash_blake3: None,
                document_uuid: built.photo.uuid.clone(),
                source_id: ctx.name.to_string(),
                upstream_cursor: None,
                render_unit_key: Some(RENDER_UNIT.to_string()),
                render_version: RENDER_VERSION,
                rows: row.into_iter().collect(),
                sections: vec![built.section],
                front: built.front,
                edges: Vec::new(),
                contacts: Vec::new(),
                data_nodes: vec![own],
                filings: tree.filings,
                photos: vec![built.photo],
                problems: built.problems,
            })?;
            emitted += 1;
            ctx.progress.inc(1);
        }
        ctx.report_entity_problems(
            &ReadScope::Whole(vec!["Adobe_AdditionalMetadata"]),
            &xmp_problems(ctx.name, &catalog),
        )?;
        ctx.report_entity_problems(
            &ReadScope::Whole(vec!["Adobe_images"]),
            &assumed_utc_problems(ctx.name, read_as_utc),
        )?;
        let inputs: Vec<Input> = read::TABLES
            .iter()
            .map(|t| Input::whole_table(*t))
            .collect();
        ctx.finish(
            &[datalib_etl_render::inputs::RenderUnit {
                key: RENDER_UNIT.to_string(),
                inputs,
            }],
            Some(&head),
        )?;
        Ok(format!("photos={emitted}"))
    }
}

/// The catalog file's name without its folder or `.lrcat`.
fn catalog_name(path: Option<&str>) -> Option<&str> {
    let file = path?.rsplit(['/', '\\']).next()?;
    Some(file.strip_suffix(".lrcat").unwrap_or(file)).filter(|n| !n.is_empty())
}

/// The mirror at the commit the render driver pinned, else HEAD; `None`
/// before anything is committed.
fn load(raw_path: &Path, pin: Option<&str>) -> Result<Option<(String, Catalog)>> {
    let db = datalib_etl::raw_layout::entities_db(raw_path);
    if !db.exists() {
        anyhow::bail!(
            "lightroom mirror not found at {} — run the download step first",
            db.display()
        );
    }
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async move {
            let Some(reader) = datalib_etl::doltlite_raw::open_reader(&db, pin)
                .await
                .with_context(|| format!("open the lightroom mirror {}", db.display()))?
            else {
                return Ok(None);
            };
            let catalog = read::load(reader.pool()).await;
            let head = reader.pin().commit().to_string();
            reader.close().await;
            Ok(Some((head, catalog?)))
        })
    })
}

/// A source mirrored with `skip_xmp` has no titles and, for most photos,
/// no recorded time zone. Said once, on the table, and cleared by the run
/// that finds the packets again.
fn xmp_problems(source_id: &str, catalog: &Catalog) -> Vec<ProblemRow> {
    if catalog.xmp_mirrored || catalog.images.is_empty() {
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

/// Photos whose metadata records no time zone, in a source that names
/// none, have their times read as UTC. One setting fixes all of them, so
/// it is said once, on the source, with how many there are; the run that
/// finds none clears it.
fn assumed_utc_problems(source_id: &str, photos: usize) -> Vec<ProblemRow> {
    let counted = match photos {
        0 => return Vec::new(),
        1 => "1 photo records".to_string(),
        n => format!("{n} photos record"),
    };
    vec![ProblemRow::new(
        source_id,
        Stage::Render,
        Scope::Entity("Adobe_images:captureTime"),
        None,
        Outcome::Nulled,
        Problem::lossy_explained(
            "capture_time_assumed_utc",
            Some("created_at".to_string()),
            &format!(
                "{counted} no time zone and the source names none \
                 (`capture_time_zone`), so their times are read as UTC; \
                 `time_zone:unknown` lists them"
            ),
        )
        .severity(Severity::Warning),
        Some(RENDER_VERSION),
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The photos read as UTC are one warning, counting them and naming
    /// both the setting that fixes them and the search that lists them.
    #[test]
    fn photos_read_as_utc_are_one_warning_that_counts_them() {
        assert!(assumed_utc_problems("lightroom", 0).is_empty());
        let one = assumed_utc_problems("lightroom", 1);
        let many = assumed_utc_problems("lightroom", 112_179);
        assert_eq!(one.len(), 1);
        assert_eq!(many.len(), 1);
        assert!(
            one[0].sample.starts_with("1 photo records no time zone"),
            "{}",
            one[0].sample
        );
        assert!(
            many[0]
                .sample
                .starts_with("112179 photos record no time zone"),
            "{}",
            many[0].sample
        );
        assert!(
            many[0].sample.ends_with("`time_zone:unknown` lists them"),
            "{}",
            many[0].sample
        );
        assert_eq!(many[0].rule.as_deref(), Some("capture_time_assumed_utc"));
        assert_eq!(many[0].severity, Severity::Warning);
        assert_eq!(
            one[0].problem_uuid, many[0].problem_uuid,
            "a mute outlives the count"
        );
    }

    /// The `skip_xmp` warning names both things the source goes without;
    /// cut at 80 characters it stopped before either.
    #[test]
    fn the_skip_xmp_warning_is_kept_whole() {
        let catalog = Catalog {
            images: [(1, read::ImageRow::default())].into(),
            ..Catalog::default()
        };
        let rows = xmp_problems("lightroom", &catalog);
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
