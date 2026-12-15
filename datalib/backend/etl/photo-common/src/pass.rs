//! One render pass over a photo source's raw store: which photos it
//! renders, read a page at a time, each photo its own render unit
//! (README.md §"A pass").

use std::collections::HashSet;

use anyhow::Result;
use datalib_etl::doltlite_raw;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::Input;
use datalib_etl_render::pages::{block_on, KeyColumn, RenderUnitPages};
use datalib_etl_render::processor::RenderCtx;
use sqlx::SqlitePool;

/// One photo of a page, as its source read it.
pub enum PagePhoto {
    /// Its document, under the render unit `key`, and the rows it was
    /// built from that the source declares (`README.md` §"What a photo
    /// declares").
    Built {
        key: String,
        doc: Box<RenderedDocument>,
        inputs: Vec<Input>,
    },
    /// Left out on purpose, as a photo in the trash is: its document goes.
    Excluded { key: String },
}

/// What a pass did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Rendered {
    /// It walked every photo, so what it counts is the whole source's.
    pub every: bool,
    pub photos: usize,
    pub excluded: usize,
    /// Photos the pass looked for that the store no longer holds.
    pub gone: usize,
}

/// Renders the photos a run has to, `ctx.page_size.render_units` at a
/// time: every key in `key` when nothing narrows the run, else the ones
/// `changed` names (the source's own scan of what moved, by render unit
/// key) and the ones the driver found stale. `page` reads and builds
/// one page's photos; a key it returns nothing for is a photo that is
/// gone, declared with nothing so its document goes.
pub fn run(
    ctx: &RenderCtx<'_>,
    pool: &SqlitePool,
    key: KeyColumn,
    changed: Option<&HashSet<String>>,
    mut page: impl FnMut(&[String]) -> Result<Vec<PagePhoto>>,
) -> Result<Rendered> {
    let wanted = ctx.raw_range().narrow(changed);
    let size = ctx.page_size.render_units;
    let mut done = Rendered {
        every: wanted.is_none(),
        ..Rendered::default()
    };
    let mut pages = match wanted {
        None => RenderUnitPages::walk(key, size),
        Some(keys) => {
            ctx.progress.set_length(Some(keys.len() as u64));
            RenderUnitPages::listed(keys, size)
        }
    };
    while let Some(keys) = block_on(pages.next(pool))? {
        let mut seen: HashSet<String> = HashSet::new();
        for photo in page(&keys)? {
            match photo {
                PagePhoto::Built { key, doc, inputs } => {
                    ctx.emit_doc(*doc)?;
                    ctx.declare_render_unit(&key, &inputs)?;
                    done.photos += 1;
                    seen.insert(key);
                }
                PagePhoto::Excluded { key } => {
                    ctx.exclude_render_unit(&key)?;
                    done.excluded += 1;
                    seen.insert(key);
                }
            }
        }
        for gone in keys.iter().filter(|k| !seen.contains(*k)) {
            ctx.declare_render_unit(gone, &[])?;
            done.gone += 1;
        }
        ctx.progress.inc(keys.len() as u64);
    }
    Ok(done)
}

/// What the rows of `tables` that moved between the run's cursor and
/// `to` point at, each through its `(table, column)`: the `Z_PK` or
/// `id_local` of the photo a row of a photo's facts belongs to. A table
/// `to` does not hold has no rows to have moved. `None` when there is no
/// cursor, or a table cannot be diffed (a schema change): the pass then
/// renders every photo.
pub async fn changed_owners(
    pool: &SqlitePool,
    from: Option<&str>,
    to: &str,
    columns: &[(&str, &str)],
) -> Result<Option<HashSet<i64>>> {
    let Some(from) = from else {
        return Ok(None);
    };
    let mut owners = HashSet::new();
    for (table, column) in columns {
        if !doltlite_raw::table_exists(pool, table).await? {
            continue;
        }
        match doltlite_raw::changed_column::<i64>(pool, table, column, from, to).await {
            Ok(values) => owners.extend(values),
            Err(e) => {
                tracing::warn!(
                    table,
                    from,
                    error = %format!("{e:#}"),
                    "the cursor cannot be diffed; rendering every photo"
                );
                return Ok(None);
            }
        }
    }
    Ok(Some(owners))
}
