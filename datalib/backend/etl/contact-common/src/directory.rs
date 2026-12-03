//! A source's directory of the people it knows: one `People` place and a
//! card for each person, emitted together as one render unit that reads
//! whole tables. Once any of those tables moves, every card is rendered
//! again, so a person the source no longer lists loses theirs.

use anyhow::{Context, Result};
use datalib_etl::progress::Progress;
use datalib_etl_render::grid_index::{RenderedDocument, RenderedNode};
use datalib_etl_render::inputs::Input;
use datalib_etl_render::processor::{Containers, RenderCtx};
use datalib_schema::data_nodes::DataNodeRow;

use crate::render::{render_all, ContactRenderProfile};
use crate::types::ContactDoc;

/// Emits `places` (each source's `People`, placed) and `cards` under
/// `unit` when the driver finds it stale; nothing otherwise.
pub fn emit_directory(
    ctx: &RenderCtx<'_>,
    unit: &Containers<'_>,
    profile: &ContactRenderProfile,
    directory: impl FnOnce() -> Result<(Vec<DataNodeRow>, Vec<ContactDoc>)>,
) -> Result<()> {
    if !ctx.raw_range().is_stale(unit.render_unit_key) {
        return Ok(());
    }
    let (places, cards) = directory()?;
    for place in places {
        ctx.emit_node(RenderedNode::new(
            place,
            unit.provider,
            unit.source_label,
            unit.render_unit_key,
            unit.render_version,
        ))?;
    }
    let mut on_doc = |mut doc: RenderedDocument| {
        doc.render_unit_key = Some(unit.render_unit_key.to_string());
        ctx.emit_doc(doc)
    };
    render_all(profile, &cards, ctx.name, &Progress::noop(), &mut on_doc)
        .with_context(|| format!("render {}'s people", ctx.name))?;
    let inputs: Vec<Input> = unit.reads.iter().map(|t| Input::whole_table(*t)).collect();
    ctx.declare_render_unit(unit.render_unit_key, &inputs)
}
