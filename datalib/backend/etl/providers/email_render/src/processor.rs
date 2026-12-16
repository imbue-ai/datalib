//! The render step for the email source: its planner and the
//! [`RenderProcessor`] it plans.

use crate::render::render::{unmatched_label_rows, OutlinkFormat, SOURCE_LABEL};
use anyhow::Result;
use async_trait::async_trait;
use datalib_etl::processor::PlanContext;
use datalib_etl_email::ingest;
use datalib_etl_email_config::EmailOutlink;
use datalib_etl_email_config::EmailRenderConfig;
use datalib_etl_render::processor::{
    plan_source_render, Containers, NodeName, ReadScope, RenderCtx, RenderProcessor, SourceRender,
};
use datalib_schema::providers::Provider;
use std::path::Path;

/// The render step's processor, always planned: it renders whatever is in
/// the raw store.
pub fn plan_render(
    ctx: PlanContext,
    config: EmailRenderConfig,
) -> Result<Vec<Box<dyn RenderProcessor>>> {
    let outlink = config.outlink_format.map(outlink_format);
    Ok(plan_source_render(
        ctx,
        config.common.raw_path(),
        EmailRender {
            outlink,
            only_render_labels: config.only_render_labels.clone(),
        },
    ))
}

/// Email's render processor — reads the raw store and hands one rendered
/// markdown per thread to `RenderCtx`'s document callback.
pub struct EmailRender {
    outlink: Option<OutlinkFormat>,
    /// Render only threads with at least one email under one of these mailbox
    /// label paths (empty = render everything extracted).
    only_render_labels: Vec<String>,
}

#[async_trait]
impl SourceRender for EmailRender {
    const PROVIDER: &'static str = "email";

    fn render_version(&self) -> u32 {
        crate::render::render::RENDER_VERSION
    }

    // Both params change the rendered output for documents the diff
    // would never surface, so a change to either re-renders everything.
    fn render_params(&self) -> serde_json::Value {
        datalib_etl_chat_common::render::layout_params_with(crate::render::render::render_params(
            self.outlink,
            &self.only_render_labels,
        ))
    }

    fn nodes_of_record(&self, _source_id: &str, table: &str, id: &str) -> Vec<NodeName> {
        use datalib_etl::blob_cas::CasEdgeRow;
        use datalib_etl::bulk::BulkUpsertable;
        use datalib_etl_email::ingest::ids::KIND_EMAIL;
        use datalib_etl_email::ingest::listed::LISTED;
        use datalib_etl_email::ingest::schema_raw::{EmlBlobRow, REMOTE_MEDIA};
        let email = match table {
            "emails" | LISTED => Some(id),
            t if t == EmlBlobRow::TABLE || t == REMOTE_MEDIA => EmlBlobRow::owner_id_of(id),
            _ => None,
        };
        email
            .map(|id| NodeName::Upstream(KIND_EMAIL, id.to_string()))
            .into_iter()
            .collect()
    }

    async fn run(&self, raw_path: &Path, ctx: &RenderCtx<'_>) -> Result<String> {
        use crate::render::parse::open;
        use crate::render::render::{
            containers, render_store, PageEnd, CONTAINERS_READ, CONTAINERS_RENDER_UNIT,
        };

        let db = ingest::db_path_for(raw_path);
        if !db.exists() {
            tracing::info!(
                source = %ctx.name,
                db = %db.display(),
                "email render: no raw db — skipping",
            );
            return Ok("skipped (no raw db)".into());
        }

        let Some(store) = open(&db, ctx.raw_range(), &self.only_render_labels)? else {
            return Ok("rendered".into());
        };
        // `threads` is read by no render, so a stale parse problem on
        // one is cleared with the rest.
        ctx.report_unparsed(
            &ReadScope::Whole(vec!["accounts", "mailboxes", "threads"]),
            &store.unparsed,
            Some(self.render_version()),
        )?;
        ctx.report_entity_problems(
            &ReadScope::Whole(vec!["config"]),
            &unmatched_label_rows(
                &store.shared,
                ctx.name,
                &self.only_render_labels,
                self.render_version(),
            ),
        )?;
        ctx.emit_containers(
            &Containers {
                render_unit_key: CONTAINERS_RENDER_UNIT,
                reads: CONTAINERS_READ,
                provider: Provider::Email,
                source_label: SOURCE_LABEL,
                render_version: self.render_version(),
            },
            || Ok(containers(ctx.name, &store.shared)),
        )?;
        // Each page is declared before the next is read. A stale thread
        // no email still belongs to builds no chat: declared with
        // nothing, its documents go once the diff says its emails left.
        // One the label filter keeps out goes by `exclude_render_unit`.
        // The rendered ones follow and replace that.
        let mut on_page = |page: PageEnd| -> Result<()> {
            ctx.declare_empty(page.looked_at.iter().map(String::as_str))?;
            for thread in &page.rendered.excluded {
                ctx.exclude_render_unit(thread)?;
            }
            ctx.declare_render_units(&page.rendered.render_units)
        };
        let rendered = render_store(
            &store,
            ctx.name,
            self.outlink,
            ctx.page_size,
            ctx.progress,
            &mut |md| ctx.emit_doc(md),
            &mut on_page,
        );
        let head = store.scan.new_head.clone();
        store.close();
        rendered?;
        if let Some(head) = head {
            ctx.consumed(&head);
        }
        Ok("rendered".into())
    }
}

fn outlink_format(f: EmailOutlink) -> OutlinkFormat {
    match f {
        EmailOutlink::Gmail => OutlinkFormat::Gmail,
        EmailOutlink::Fastmail => OutlinkFormat::Fastmail,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl::doltlite_raw::commit_run;
    use datalib_etl::progress::Progress;
    use datalib_etl_email::ingest::db::RawDb;
    use datalib_etl_render::processor::RenderUnitEnd;
    use datalib_schema::problems::ProblemRow;

    /// What one render reports under each scope, against a store that
    /// holds no mailboxes.
    async fn reports(raw: &Path, only_render_labels: &[&str]) -> Vec<(ReadScope, Vec<ProblemRow>)> {
        let render = EmailRender {
            outlink: None,
            only_render_labels: only_render_labels.iter().map(|l| l.to_string()).collect(),
        };
        let out = tempfile::tempdir().unwrap();
        let progress = Progress::noop();
        let mut reported = Vec::new();
        let mut on_doc = |_| Ok(());
        let mut on_declare = |_: &str, _: RenderUnitEnd<'_>| Ok(());
        let mut on_problems = |scope: &ReadScope, rows: &[ProblemRow]| {
            reported.push((scope.clone(), rows.to_vec()));
            Ok(())
        };
        let ctx = RenderCtx::new(
            "mail",
            out.path(),
            "2364-01-01T00:00:00+00:00",
            &progress,
            None,
            None,
            None,
            &mut on_doc,
            &mut on_declare,
            &mut on_problems,
        );
        render.run(raw, &ctx).await.unwrap();
        drop(ctx);
        reported
    }

    /// The label check reaches the problems table on a real run, and a run
    /// whose config is corrected reports the `config:` scope with nothing
    /// in it, which is what clears the row.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_run_reports_an_unmatched_label_and_a_corrected_run_clears_it() {
        let dir = tempfile::tempdir().unwrap();
        let db = RawDb::open(&ingest::db_path_for(dir.path())).await.unwrap();
        commit_run(db.pool(), "sync").await.unwrap();
        db.close().await;

        let config = ReadScope::Whole(vec!["config"]);
        let typo = reports(dir.path(), &["Holodek"]).await;
        let rows = &typo.iter().find(|(s, _)| *s == config).unwrap().1;
        assert_eq!(rows.len(), 1, "{typo:?}");
        assert_eq!(rows[0].scope_key, "config:only_render_labels:Holodek");

        let corrected = reports(dir.path(), &[]).await;
        let rows = &corrected.iter().find(|(s, _)| *s == config).unwrap().1;
        assert_eq!(rows, &Vec::<ProblemRow>::new());
    }
}
