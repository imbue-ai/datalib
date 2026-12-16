//! The render step's processor for the `calendar` source: its planner
//! and the [`RenderProcessor`] it plans.

use std::path::Path;

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::processor::PlanContext;
use datalib_etl_calendar::ingest;
use datalib_etl_calendar_config::CalendarRenderConfig;
use datalib_etl_contact_common::{
    account_directory, emit_directory, Account, AccountIds, ContactRenderProfile,
    PEOPLE_RENDER_UNIT,
};
use datalib_etl_render::processor::{
    plan_source_render, Containers, NodeName, ReadScope, RenderCtx, RenderProcessor, SourceRender,
};
use datalib_schema::providers::Provider;

pub fn plan_render(
    ctx: PlanContext,
    config: CalendarRenderConfig,
) -> Result<Vec<Box<dyn RenderProcessor>>> {
    Ok(plan_source_render(
        ctx,
        config.common.raw_path(),
        CalendarRender,
    ))
}

pub struct CalendarRender;

#[async_trait]
impl SourceRender for CalendarRender {
    const PROVIDER: &'static str = "calendar";

    fn render_version(&self) -> u32 {
        crate::render::render::RENDER_VERSION
    }

    fn nodes_of_record(&self, source_id: &str, table: &str, id: &str) -> Vec<NodeName> {
        crate::render::nodes_of_record(source_id, table, id)
    }

    async fn run(&self, raw_path: &Path, ctx: &RenderCtx<'_>) -> Result<String> {
        use crate::render::{parse, render};

        let db_path = ingest::db_path_for(raw_path);
        let parsed = parse::parse(&db_path, ctx.raw_range())
            .with_context(|| format!("calendar parse {}", db_path.display()))?;
        let Some(parsed) = parsed else {
            return Ok("no raw store yet".into());
        };
        ctx.report_unparsed(
            &ReadScope::Whole(vec!["ics_objects", "google_events", "calendly_events"]),
            &parsed.unparsed,
            Some(self.render_version()),
        )?;
        let mut on_doc = |md| ctx.emit_doc(md);
        let rendered = render::render_all(
            &parsed,
            ctx.name,
            ctx.progress,
            ctx.raw_range(),
            &mut on_doc,
        )
        .context("calendar render_all")?;
        ctx.emit_containers(
            &Containers {
                render_unit_key: render::CONTAINERS_RENDER_UNIT,
                reads: render::CONTAINERS_READ,
                provider: Provider::Calendar,
                source_label: render::source_label(parsed.account.as_ref()),
                render_version: self.render_version(),
            },
            || Ok(rendered.calendars.clone()),
        )?;
        emit_people(
            ctx,
            render::source_label(parsed.account.as_ref()),
            render::account_of(parsed.account.as_ref()).as_ref(),
        )?;
        for key in &rendered.gone {
            ctx.exclude_render_unit(key)?;
        }
        ctx.finish(&rendered.render_units, parsed.head.as_deref())?;
        Ok("rendered".into())
    }
}

/// The account's card under the source's `People`, from the `accounts`
/// row alone.
fn emit_people(ctx: &RenderCtx<'_>, source_label: &str, account: Option<&Account>) -> Result<()> {
    use crate::render::{ids, render::RENDER_VERSION};
    emit_directory(
        ctx,
        &Containers {
            render_unit_key: PEOPLE_RENDER_UNIT,
            reads: &["accounts"],
            provider: Provider::Calendar,
            source_label,
            render_version: RENDER_VERSION,
        },
        &ContactRenderProfile {
            provider: Provider::Calendar,
            source_label: source_label.to_string(),
            contact_kind: datalib_etl_contact_common::kinds::CONTACT,
            contact_entity_kind: ids::KIND_USER,
            render_version: RENDER_VERSION,
        },
        || {
            Ok(account_directory(account, ctx.name, |handle| AccountIds {
                people: ids::people(ctx.name).uuid,
                card: ids::user(ctx.name, handle.as_str()).uuid,
            }))
        },
    )
}
