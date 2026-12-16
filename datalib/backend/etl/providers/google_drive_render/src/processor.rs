//! The render step for the google_drive source: its planner and the
//! [`RenderProcessor`] it plans.

use std::path::Path;

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::processor::PlanContext;
use datalib_etl_contact_common::{
    account_directory, emit_directory, Account, AccountIds, ContactRenderProfile,
    PEOPLE_RENDER_UNIT,
};
use datalib_etl_google_drive::ingest::schema_raw::{DATA_TABLES, DRIVES, FILES, FOLDERS};
use datalib_etl_google_drive::ingest::{db_path_for, RawDb};
use datalib_etl_google_drive_config::GoogleDriveRenderConfig;
use datalib_etl_render::inputs::{Inputs, RenderUnit};
use datalib_etl_render::pages::RenderUnitPages;
use datalib_etl_render::processor::{
    plan_source_render, Containers, NodeName, ReadScope, RenderCtx, RenderProcessor, SourceRender,
};
use datalib_schema::providers::Provider;

use crate::render::{render_file, FileInput, RENDER_VERSION, SOURCE_LABEL};
use crate::{ids, store};

pub fn plan_render(
    ctx: PlanContext,
    config: GoogleDriveRenderConfig,
) -> Result<Vec<Box<dyn RenderProcessor>>> {
    Ok(plan_source_render(
        ctx,
        config.common.raw_path(),
        GoogleDriveRender,
    ))
}

struct GoogleDriveRender;

#[async_trait]
impl SourceRender for GoogleDriveRender {
    const PROVIDER: &'static str = "google_drive";

    fn render_version(&self) -> u32 {
        RENDER_VERSION
    }

    fn nodes_of_record(&self, source_id: &str, table: &str, id: &str) -> Vec<NodeName> {
        // Each table but `folders` and `drives` keys its rows by the
        // file's id, alone or before a `#`.
        let file = id.split('#').next().unwrap_or(id);
        match table {
            FOLDERS => vec![ids::folder(source_id, id).into()],
            DRIVES => vec![ids::drive(source_id, id).into()],
            t if DATA_TABLES.contains(&t) => vec![ids::file(source_id, file).into()],
            _ => Vec::new(),
        }
    }

    async fn run(&self, raw_path: &Path, ctx: &RenderCtx<'_>) -> Result<String> {
        let db_path = db_path_for(raw_path);
        if !db_path.exists() {
            return Ok("no store yet".to_string());
        }
        // On this thread rather than as part of the `Send` future
        // `async_trait` builds: the store's loader's future is not one
        // rustc can prove `Send` for every lifetime.
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async {
                let Some(db) = RawDb::open_reader(&db_path, ctx.raw_range().pin).await? else {
                    return Ok("nothing committed yet".to_string());
                };
                let blob_step = datalib_etl::blob_cas::step_of_tree(raw_path);
                let result = render_all(&db, ctx, &blob_step).await;
                db.close().await;
                result
            })
        })
    }
}

/// The render unit every folder and drive is emitted under. Which folders
/// a file is in comes from all of these, so a change to any names it.
const FOLDERS_RENDER_UNIT: &str = "folders";
const FOLDERS_READ: &[&str] = &["folders", "drives", "file_parents", "files", "captures"];

/// The account's card under the source's `People`. Any file may name
/// the account, so the card reads every listing entry.
fn emit_people(ctx: &RenderCtx<'_>, account: Option<&Account>) -> Result<()> {
    emit_directory(
        ctx,
        &Containers {
            render_unit_key: PEOPLE_RENDER_UNIT,
            reads: &[FILES],
            provider: Provider::GoogleDrive,
            source_label: SOURCE_LABEL,
            render_version: RENDER_VERSION,
        },
        &ContactRenderProfile {
            provider: Provider::GoogleDrive,
            source_label: SOURCE_LABEL.to_string(),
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

/// The folders and the account's card, then the files a page at a time,
/// each page's render units declared before the next is read.
async fn render_all(db: &RawDb, ctx: &RenderCtx<'_>, blob_step: &str) -> Result<String> {
    let head = db.pin().map(|p| p.commit().to_string());
    let listing = store::load(db, ctx.raw_range()).await?;
    ctx.progress
        .set_length(Some(listing.documents.len() as u64));
    ctx.emit_containers(
        &Containers {
            render_unit_key: FOLDERS_RENDER_UNIT,
            reads: FOLDERS_READ,
            provider: Provider::GoogleDrive,
            source_label: SOURCE_LABEL,
            render_version: RENDER_VERSION,
        },
        || Ok(listing.places.containers(ctx.name, &listing.all_documents)),
    )?;
    emit_people(ctx, store::account(db).await?.as_ref())?;
    let mut rendered = 0;
    let mut pages = RenderUnitPages::listed(
        listing.documents.iter().cloned(),
        ctx.page_size.render_units,
    );
    while let Some(files) = pages.next(db.pool()).await? {
        let page = store::load_page(db, &files).await?;
        let mut render_units: Vec<RenderUnit> = Vec::with_capacity(files.len());
        for file_id in files {
            ctx.progress.inc(1);
            let (Some(entry), Some(capture)) =
                (page.entries.get(&file_id), page.captures.get(&file_id))
            else {
                anyhow::bail!("{file_id} is a captured file at this commit and read without its entry or capture");
            };
            let native = store::native(db, &file_id, capture).await?;
            let inputs = Inputs::default();
            let comments: &[(String, serde_json::Value)] =
                page.comments.get(&file_id).map_or(&[], Vec::as_slice);
            let md = render_file(
                ctx.name,
                &FileInput {
                    file_id: &file_id,
                    entry,
                    capture,
                    native: native.as_ref(),
                    blob_step,
                    comments,
                    places: &listing.places,
                },
                &inputs,
            )?;
            ctx.emit_doc(md)
                .with_context(|| format!("store the document for {file_id}"))?;
            render_units.push(RenderUnit {
                key: file_id,
                inputs: inputs.declared(),
            });
        }
        ctx.declare_render_units(&render_units)?;
        rendered += render_units.len();
    }
    let unrendered: Vec<_> = listing
        .unrendered_row(ctx.name, RENDER_VERSION)
        .into_iter()
        .collect();
    ctx.report_entity_problems(
        &ReadScope::Whole(vec![crate::store::UNRENDERED]),
        &unrendered,
    )?;
    // A file that does not render, or one with no capture, renders nothing,
    // and is excluded so that whatever document it had is deleted.
    for id in &listing.others {
        ctx.exclude_render_unit(id)?;
    }
    // A file whose listing entry is gone: its document is deleted once its
    // raw rows are, which the driver reads from the diff.
    let gone: Vec<&String> = listing
        .render
        .iter()
        .flatten()
        .filter(|id| !listing.listed.contains(*id))
        .collect();
    ctx.declare_empty(gone.iter().map(|s| s.as_str()))?;
    if let Some(head) = &head {
        ctx.consumed(head);
    }
    Ok(format!("rendered {rendered} file(s)"))
}
