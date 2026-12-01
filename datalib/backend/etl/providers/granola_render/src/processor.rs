//! The render step for the granola source: its planner and the
//! [`RenderProcessor`] it plans.

use std::path::Path;

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::processor::PlanContext;
use datalib_etl_granola::ingest::schema_raw::{MEETINGS, TRANSCRIPTS};
use datalib_etl_granola::ingest::{db_path_for, RawDb};
use datalib_etl_granola_config::GranolaRenderConfig;
use datalib_etl_render::inputs::{Inputs, RenderUnit};
use datalib_etl_render::processor::{plan_source_render, RenderCtx, RenderProcessor, SourceRender};

use crate::ids;
use crate::meeting::{lines, Meeting};
use crate::render::{build, RENDER_VERSION};
use crate::store;

pub fn plan_render(
    ctx: PlanContext,
    config: GranolaRenderConfig,
) -> Result<Vec<Box<dyn RenderProcessor>>> {
    Ok(plan_source_render(
        ctx,
        config.common.raw_path(),
        GranolaRender,
    ))
}

struct GranolaRender;

#[async_trait]
impl SourceRender for GranolaRender {
    const PROVIDER: &'static str = "granola";

    fn render_version(&self) -> u32 {
        RENDER_VERSION
    }

    /// A fetch problem names a meeting by its id; it belongs on that
    /// meeting's document.
    fn item_of_entity(&self, source_id: &str, table: &str, id: &str) -> Option<String> {
        (table == MEETINGS.table || table == TRANSCRIPTS.table)
            .then(|| ids::meeting(source_id, id).uuid)
    }

    async fn run(&self, raw_path: &Path, ctx: &RenderCtx<'_>) -> Result<String> {
        let db_path = db_path_for(raw_path);
        if !db_path.exists() {
            return Ok("no store yet".to_string());
        }
        let Some(db) = RawDb::open_reader(&db_path, ctx.raw_range().pin).await? else {
            return Ok("nothing committed yet".to_string());
        };
        let result = render_all(&db, ctx).await;
        db.close().await;
        result
    }
}

async fn render_all(db: &RawDb, ctx: &RenderCtx<'_>) -> Result<String> {
    let head = db.pin().map(|p| p.commit().to_string());
    let store = store::load(db, ctx.raw_range()).await?;
    let ids: Vec<&String> = store
        .meetings
        .keys()
        .filter(|id| store.renders(id))
        .collect();
    ctx.progress.set_length(Some(ids.len() as u64));
    let mut units: Vec<RenderUnit> = Vec::new();
    for id in ids {
        ctx.progress.inc(1);
        let meeting = Meeting::from_payload(&store.meetings[id])
            .with_context(|| format!("read meeting {id}"))?;
        let transcript = match store::transcript(db, id).await? {
            Some(t) => Some(lines(&t).with_context(|| format!("read the transcript of {id}"))?),
            None => None,
        };
        let inputs = Inputs::default();
        let doc = build(
            ctx.name,
            &meeting,
            transcript.as_deref(),
            store.account_email(),
            &inputs,
        );
        ctx.emit_doc(doc)
            .with_context(|| format!("store the document for meeting {id}"))?;
        units.push(RenderUnit {
            key: id.clone(),
            inputs: inputs.declared(),
        });
    }
    // A meeting the store no longer names: its document goes.
    let gone: Vec<&String> = store
        .render
        .iter()
        .flatten()
        .filter(|id| !store.meetings.contains_key(*id))
        .collect();
    ctx.declare_empty(gone.iter().map(|s| s.as_str()))?;
    let rendered = units.len();
    ctx.finish(&units, head.as_deref())?;
    Ok(format!("rendered {rendered} meeting(s)"))
}
