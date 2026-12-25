//! What [`crate::render`] takes: a `NormalizedContact` — who the person is —
//! and what rendering it as a document needs besides, which is the
//! render framework's business and never part of the person.

use datalib_contact_schema::NormalizedContact;
use datalib_handle::Handle;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::problems::Problem;

#[derive(Debug, Clone)]
pub struct ContactDoc {
    pub contact: NormalizedContact,
    /// The document's id: its `document_uuid` and node `uuid`,
    /// minted by the provider through `datalib_id` from `contact.key`.
    pub doc_uuid: String,
    /// The address book, or LinkedIn's single "Connections" list, the
    /// card is filed in: the grid's `channel`, and nowhere else.
    pub group_label: String,
    /// The address book as a container, a place, where upstream keeps
    /// one, or the source's `People` place ([`crate::render::people_node`]);
    /// `None` leaves the card at the top of its source. Its
    /// `document_uuid` and place in the tree are filled at render.
    pub address_book: Option<DataNodeRow>,
    /// The groups the card is filed under, each a place in its address
    /// book, described as every card naming it describes it
    /// ([`crate::render::card_node`] for a group's own card). Empty where
    /// upstream keeps none.
    pub groups: Vec<DataNodeRow>,
    /// For a group, the handle each of `contact.members` is drawn by (in
    /// its order, `None` where the member has none), so its page lists
    /// them as chips. Empty for a person.
    pub member_handles: Vec<Option<Handle>>,
    /// The account the id was minted under, for
    /// `datalib_nodes.upstream_account`; `None` when the record names none.
    pub upstream_account: Option<String>,
    /// Every raw row the card was built from, for incrementality.
    pub inputs: Vec<datalib_etl_render::inputs::Input>,
    /// The names of the address books whose copy of this card says
    /// something else of it, which this page does not show.
    pub differs_in: Vec<String>,
    /// What the provider could not do with the card: a photo its blob
    /// store lacks.
    pub problems: Vec<Problem>,
}
