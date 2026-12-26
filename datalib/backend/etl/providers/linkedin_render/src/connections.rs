//! A connection as its card.

use datalib_contact_schema::{ContactHandle, ContactKind, Detail, NormalizedContact};
use datalib_etl_contact_common::{kinds::CONTACT, people_node, ContactDoc, ContactRenderProfile};
use datalib_handle::Handle;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::ids;
use crate::raw::field;
use crate::render::{RENDER_VERSION, SOURCE_LABEL};

/// Human label + grouping for every LinkedIn connection.
const GROUP_LABEL: &str = "Connections";

pub fn profile() -> ContactRenderProfile {
    ContactRenderProfile {
        provider: Provider::Linkedin,
        source_label: SOURCE_LABEL.to_string(),
        contact_kind: CONTACT,
        contact_entity_kind: ids::KIND_CONNECTION,
        render_version: RENDER_VERSION,
    }
}

/// The place every card is in.
pub fn people(source_id: &str) -> DataNodeRow {
    people_node(source_id, ids::people(source_id).uuid)
}

pub fn card(source_id: &str, row: &Value) -> ContactDoc {
    let url = field(row, "URL");
    let name = full_name(row);
    let id = match url {
        Some(url) => ids::connection(source_id, url),
        None => {
            let company = field(row, "Company").unwrap_or("");
            ids::connection_without_url(source_id, &name, company)
        }
    };
    let said = |column| field(row, column).map(String::from);
    let connected_on = said("Connected On");

    let mut person = NormalizedContact::new(source_id, id.natural_key, ContactKind::Person);
    person.names = (!name.is_empty()).then_some(name).into_iter().collect();
    person.org = said("Company");
    person.title = said("Position");
    let email = said("Email Address").map(|e| ContactHandle::email(None, e));
    let profile = url.and_then(Handle::linkedin_profile_url);
    person.handles = email
        .into_iter()
        .chain(profile.map(ContactHandle::of))
        .collect();
    person.created_at = connected_on.as_deref().and_then(connected_on_to_stamp);
    // As LinkedIn writes it, beside the stamp the grid sorts on.
    person.details = connected_on
        .map(|day| Detail::new("Connected On", day))
        .into_iter()
        .collect();
    person.source_url = said("URL");
    ContactDoc {
        differs_in: Vec::new(),
        contact: person,
        doc_uuid: id.uuid,
        group_label: GROUP_LABEL.to_string(),
        address_book: Some(people(source_id)),
        groups: Vec::new(),
        member_handles: Vec::new(),
        upstream_account: None,
        inputs: Vec::new(),
        problems: Vec::new(),
    }
}

/// `16 Jun 2026`, a day with no time and no zone, as midnight UTC of it:
/// the day is right for sorting, and the card shows it as written.
fn connected_on_to_stamp(s: &str) -> Option<String> {
    jiff::civil::Date::strptime("%d %b %Y", s)
        .ok()
        .map(|d| format!("{d}T00:00:00+00:00"))
}

fn full_name(p: &Value) -> String {
    let names = ["First Name", "Last Name"];
    let names: Vec<&str> = names.iter().filter_map(|n| field(p, n)).collect();
    names.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row() -> Value {
        json!({
            "First Name": "Angelica",
            "Last Name": "Lim, Ph.D.",
            "URL": "https://www.linkedin.com/in/angelicajeannelim",
            "Email Address": "",
            "Company": "Simon Fraser University",
            "Position": "Associate Professor",
            "Connected On": "16 Jun 2026",
        })
    }

    #[test]
    fn maps_connection_card() {
        let c = card("li", &row());
        assert_eq!(c.contact.name(), Some("Angelica Lim, Ph.D."));
        // Identity + web link both come from the profile URL.
        assert_eq!(
            c.doc_uuid,
            ids::connection("li", "https://www.linkedin.com/in/angelicajeannelim").uuid
        );
        assert_eq!(
            c.contact.source_url.as_deref(),
            Some("https://www.linkedin.com/in/angelicajeannelim")
        );
        assert_eq!(c.group_label, "Connections");
        // The bare `16 Jun 2026` date is normalized to an offset-bearing
        // RFC 3339 timestamp (midnight UTC) so the grid can sort/derive
        // `created_at_utc` from it — a raw `16 Jun 2026` would render
        // verbatim and sort wrong. The original text survives as the
        // `Connected On` field below.
        assert_eq!(
            c.contact.created_at.as_deref(),
            Some("2026-06-16T00:00:00+00:00")
        );
        assert_eq!(c.contact.org.as_deref(), Some("Simon Fraser University"));
        assert_eq!(c.contact.title.as_deref(), Some("Associate Professor"));
        // The profile is a handle; an empty Email Address is none.
        let handles: Vec<_> = c.contact.handles.iter().map(|h| h.handle.clone()).collect();
        assert_eq!(handles, [Handle::linkedin("angelicajeannelim")]);
        assert_eq!(c.contact.details[0].value, "16 Jun 2026");
    }

    #[test]
    fn connected_on_normalizes_to_offset_bearing_midnight_utc() {
        // A bare `DD Mon YYYY` date must become a valid
        // offset-bearing created_at, and the result must round-trip through
        // the same `record_stamp_utc` the load step uses to build the
        // sortable `created_at_utc` column.
        let ts = connected_on_to_stamp("26 Oct 2020").unwrap();
        assert_eq!(ts, "2020-10-26T00:00:00+00:00");
        let utc = datalib_time::record_stamp_utc(&ts)
            .expect("normalized created_at is parseable by the load step");
        assert_eq!(utc, "2020-10-26T00:00:00.000000Z");

        // Empty / unparseable → no fabricated day.
        assert_eq!(connected_on_to_stamp(""), None);
        assert_eq!(connected_on_to_stamp("not a date"), None);
    }

    #[test]
    fn url_less_row_falls_back_to_name_hash() {
        let mut v = row();
        v["URL"] = json!("");
        let c = card("li", &v);
        assert_eq!(c.doc_uuid.len(), 36);
        assert_eq!(c.contact.source_url, None);
        // The backpointer is what the id was minted from.
        assert_eq!(c.contact.key, "Angelica Lim, Ph.D.#Simon Fraser University");
        // Two different people don't collide on the empty URL.
        let mut other = row();
        other["URL"] = json!("");
        other["First Name"] = json!("Different");
        assert_ne!(c.doc_uuid, card("li", &other).doc_uuid);
    }
}
