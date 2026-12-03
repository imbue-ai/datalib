//! A source's directory of the people it knows: one `People` place and a
//! card for each person, emitted together as one render unit that reads
//! whole tables. Once any of those tables moves, every card is rendered
//! again, so a person the source no longer lists loses theirs.

use anyhow::{Context, Result};
use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact};
use datalib_etl::progress::Progress;
use datalib_etl_render::grid_index::{RenderedDocument, RenderedNode};
use datalib_etl_render::inputs::Input;
use datalib_etl_render::processor::{Containers, RenderCtx};
use datalib_handle::Handle;
use datalib_schema::data_nodes::DataNodeRow;

use crate::render::{people_node, render_all, ContactRenderProfile};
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

/// The signed-in account, as a source's own records name it: the handle
/// its posts carry, and the name its profile gives, if any.
#[derive(Debug, Clone)]
pub struct Account {
    pub handle: Handle,
    pub name: Option<String>,
}

/// The uuids a source mints for the account's card and the `People`
/// place it is filed under.
pub struct AccountIds {
    pub people: String,
    pub card: String,
}

/// The `People` place and the account's one card in it, marked as the
/// account; nothing when the store names no account.
pub fn account_directory(
    account: Option<&Account>,
    source_id: &str,
    ids: impl FnOnce(&Handle) -> AccountIds,
) -> (Vec<DataNodeRow>, Vec<ContactDoc>) {
    let Some(account) = account else {
        return (Vec::new(), Vec::new());
    };
    let ids = ids(&account.handle);
    let mut contact =
        NormalizedContact::new(source_id, account.handle.as_str(), ContactKind::Person);
    contact.names = account.name.iter().cloned().collect();
    contact.handles = vec![ContactHandle::of(account.handle.clone())];
    contact.account = true;
    let place = people_node(source_id, ids.people);
    let card = ContactDoc {
        doc_uuid: ids.card,
        contact,
        group_label: "People".to_string(),
        address_book: Some(place.clone()),
        groups: Vec::new(),
        member_handles: Vec::new(),
        upstream_account: None,
        inputs: Vec::new(),
        problems: Vec::new(),
    };
    (vec![place], vec![card])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The account is one card, marked as the account and filed under the
    /// source's `People`; a store that names no account has neither.
    #[test]
    fn the_account_is_one_card_under_people() {
        let ids = |h: &Handle| AccountIds {
            people: "people".into(),
            card: format!("card:{}", h.as_str()),
        };
        let account = Account {
            handle: Handle::github("jlpicard").unwrap(),
            name: Some("Jean-Luc Picard".into()),
        };
        let (places, cards) = account_directory(Some(&account), "gh", ids);
        assert_eq!(places.len(), 1);
        assert_eq!(places[0].uuid, "people");
        let [card] = cards.as_slice() else {
            panic!("one card, got {}", cards.len());
        };
        assert_eq!(card.doc_uuid, "card:github:jlpicard");
        assert!(card.contact.account);
        assert_eq!(card.contact.names, ["Jean-Luc Picard"]);
        assert_eq!(
            card.contact.handles,
            [ContactHandle::of(account.handle.clone())]
        );
        assert_eq!(
            card.address_book.as_ref().map(|p| p.uuid.as_str()),
            Some("people")
        );

        let (places, cards) = account_directory(None, "gh", ids);
        assert!(places.is_empty() && cards.is_empty());
    }
}
