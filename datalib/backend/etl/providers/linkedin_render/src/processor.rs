//! The render step for the linkedin source: its planner and the
//! [`RenderProcessor`] it plans.

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::processor::PlanContext;
use datalib_etl_contact_common::{people_node, PEOPLE_RENDER_UNIT};
use datalib_etl_linkedin_config::LinkedinRenderConfig;
use datalib_etl_render::inputs::{Input, RawRange, RenderUnits};
use datalib_etl_render::not_read::{self, tables_not_read, tables_not_read_row};
use datalib_etl_render::processor::{
    plan_source_render, Containers, ReadScope, RenderCtx, RenderProcessor, SourceRender,
};
use datalib_schema::providers::Provider;
use std::path::Path;

/// One render processor, always (it renders whatever is in the raw store).
pub fn plan_render(
    ctx: PlanContext,
    config: LinkedinRenderConfig,
) -> Result<Vec<Box<dyn RenderProcessor>>> {
    Ok(plan_source_render(
        ctx,
        config.common.raw_path(),
        LinkedinRender,
    ))
}

/// What every feed's render needs to know about the source it is
/// rendering: where the raw store is, what the source is called, and
/// whose export it is.
pub struct Source<'a> {
    pub raw_dir: &'a Path,
    pub name: &'a str,
    pub account: Option<&'a str>,
    /// The export owner's handle, which their own posts and comments are
    /// written under.
    pub owner: Option<&'a datalib_handle::Handle>,
    /// The rows the account label came from, declared by every document.
    pub account_inputs: &'a [Input],
    /// The raw store as this run reads it — the driver's cursor, pin and
    /// stale set.
    pub range: RawRange<'a>,
}

/// What one feed's render run did: every render unit it looked at, named
/// first with nothing and then, for the rendered ones, with what they
/// read; and the commit it read.
#[derive(Debug, Default)]
pub struct FeedOutcome {
    pub render_units: RenderUnits,
    pub new_head: Option<String>,
    /// The store holds a connection, so the source has a `People` place.
    pub lists_people: bool,
}

/// LinkedIn's render processor — renders the four feeds (messages,
/// connections, posts, skills) and emits each rendered document through
/// `RenderCtx::emit_doc`.
struct LinkedinRender;

#[async_trait]
impl SourceRender for LinkedinRender {
    const PROVIDER: &'static str = "linkedin";

    fn render_version(&self) -> u32 {
        crate::render::RENDER_VERSION
    }

    fn render_params(&self) -> serde_json::Value {
        datalib_etl_chat_common::render::layout_params()
    }

    async fn run(&self, raw_path: &Path, ctx: &RenderCtx<'_>) -> Result<String> {
        let mut on_doc = |md| ctx.emit_doc(md);
        let account =
            crate::account::load_account(raw_path, ctx.raw_range()).context("linkedin account")?;
        let source = Source {
            raw_dir: raw_path,
            name: ctx.name,
            account: account.label.as_deref(),
            owner: account.handle.as_ref(),
            account_inputs: &account.inputs,
            range: ctx.raw_range(),
        };

        // Every message-shaped feed (DMs + AI-coach transcripts) renders.
        let messages =
            crate::render::render(&source, ctx.progress, &mut on_doc).context("linkedin render")?;
        // Connections render as first-class contacts via the shared contact
        // renderer (sibling of the chat path above).
        let connections =
            crate::connections::render_connections(&source, ctx.progress, &mut on_doc)
                .context("linkedin connections render")?;
        ctx.emit_containers(
            &Containers {
                render_unit_key: PEOPLE_RENDER_UNIT,
                reads: &["connections"],
                provider: Provider::Linkedin,
                source_label: "LinkedIn",
                render_version: crate::render::RENDER_VERSION,
            },
            || {
                Ok(connections
                    .lists_people
                    .then(|| people_node(ctx.name, crate::ids::people(ctx.name).uuid))
                    .into_iter()
                    .collect())
            },
        )?;
        // Your own posts (Shares) and the comments you left, grouped one
        // chat-style thread per post, with linkouts back to linkedin.com.
        let posts = crate::posts::render_posts(&source, ctx.progress, &mut on_doc)
            .context("linkedin posts render")?;
        // The skills on the owner's profile, one page.
        let skills = crate::skills::render_skills(&source, ctx.progress, &mut on_doc)
            .context("linkedin skills render")?;

        let not_read: Vec<_> = tables_not_read_row(
            ctx.name,
            &tables_the_render_skips(&source)?,
            crate::render::RENDER_VERSION,
        )
        .into_iter()
        .collect();
        ctx.report_entity_problems(&ReadScope::Whole(vec![not_read::SCOPE]), &not_read)?;
        // Each feed names the render units it looked at, with nothing, and then
        // the ones it rendered, with what they read — in that order, so a
        // render unit that no feed rendered ends declared with nothing and its
        // documents go. The feeds' keys never collide.
        for render_unit in messages
            .render_units
            .iter()
            .chain(&connections.render_units)
            .chain(&posts.render_units)
            .chain(&skills.render_units)
        {
            ctx.declare_render_unit(&render_unit.key, &render_unit.inputs)?;
        }
        if let Some(head) = [&messages, &connections, &posts, &skills]
            .iter()
            .find_map(|o| o.new_head.as_deref())
        {
            ctx.consumed(head);
        }
        Ok("rendered".into())
    }
}

/// The stored tables no feed here reads, with their rows.
fn tables_the_render_skips(source: &Source<'_>) -> Result<Vec<(String, i64)>> {
    let db_path = datalib_etl_linkedin::ingest::db_path_for(source.raw_dir);
    if !db_path.exists() {
        return Ok(Vec::new());
    }
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async {
            let Some(db) =
                datalib_etl_linkedin::ingest::RawDb::open_reader(&db_path, source.range.pin)
                    .await?
            else {
                return Ok(Vec::new());
            };
            let mut read = datalib_etl_linkedin::ingest::schema_raw::message_tables();
            read.extend([
                "email_addresses",
                "profile",
                "connections",
                "shares",
                "comments",
                crate::skills::TABLE,
            ]);
            let found = tables_not_read(db.pool(), &read).await;
            db.close().await;
            found
        })
    })
}
