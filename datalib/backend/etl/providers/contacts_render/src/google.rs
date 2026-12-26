//! Google's contacts and labels as cards.

use datalib_contact_schema::{ContactHandle, ContactKind, Detail};
use datalib_etl::doltlite_raw::overlay;
use datalib_etl_contacts::ingest::google::selection::{memberships, name as group_name};
use datalib_etl_contacts::ingest::google::{primary, str_of};
use datalib_handle::Handle;
use datalib_time::coerce_record_stamp;
use serde_json::{json, Value};

use crate::card::{field_label, name_from_the_rest, nonblank, Card};

/// Google files every contact under it, so it says nothing of one.
const MY_CONTACTS: &str = "contactGroups/myContacts";

/// The groups a contact is in, by resource name.
pub fn groups_of(person: &Value) -> impl Iterator<Item = &str> {
    memberships(person).filter(|group| *group != MY_CONTACTS)
}

pub fn person(resource_name: &str, v: &Value) -> Card {
    let mut card = Card::new(resource_name.to_string(), true, ContactKind::Person);
    let says = &mut card.says;
    let emails = distinct(items(v, "emailAddresses").filter_map(|e| {
        let value = str_of(e, "value")?;
        Some(ContactHandle::email(which(e), value))
    }));
    says.handles = emails;
    says.handles
        .extend(distinct(items(v, "phoneNumbers").filter_map(phone)));
    let organization = primary(v, "organizations");
    let org = organization.map(|o| org_parts(o).join(" — "));
    says.org = org.filter(|org| !org.is_empty());
    says.names = names(v);
    if says.names.is_empty() {
        let name = name_from_the_rest(&says.handles, says.org.as_deref());
        says.names.extend(name);
    }
    says.details = details(v, organization);
    says.title = organization.and_then(|o| str_of(o, "title"));
    says.note = primary(v, "biographies").and_then(|b| str_of(b, "value"));
    card
}

pub fn label(resource_name: &str, group: &Value) -> Card {
    let mut card = Card::new(resource_name.to_string(), true, ContactKind::Group);
    card.says.names = group_name(group).into_iter().collect();
    let changed = group.pointer("/metadata/updateTime");
    let changed = changed.and_then(Value::as_str);
    card.says.modified_at = changed.and_then(coerce_record_stamp);
    card
}

/// When the contact itself was last changed: Google stamps each place it
/// knows the person from, and a profile's stamp is not the card's.
/// `stamps` is what the download keeps apart of the person's `metadata`,
/// since it moves without the contact changing.
pub fn changed_at(person: &Value, stamps: Value) -> Option<String> {
    let person = overlay(person, &json!({ "metadata": stamps }));
    let sources = person.pointer("/metadata/sources")?.as_array()?;
    let own = sources.iter().find(|s| s["type"] == "CONTACT")?;
    coerce_record_stamp(own["updateTime"].as_str()?)
}

/// Every name the person has, the primary one first.
fn names(person: &Value) -> Vec<String> {
    let display = |n: &Value| str_of(n, "displayName").and_then(|n| nonblank(&n));
    let mut out: Vec<String> = Vec::new();
    let first = primary(person, "names").and_then(display);
    for name in first
        .into_iter()
        .chain(items(person, "names").filter_map(display))
    {
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// A number as typed, with the handle Google's own reading of it gives
/// where the number was typed without its country code.
fn phone(p: &Value) -> Option<ContactHandle> {
    let mut phone = ContactHandle::phone(which(p), str_of(p, "value")?);
    if phone.handle.is_none() {
        phone.handle = str_of(p, "canonicalForm").and_then(|c| Handle::tel(&c));
    }
    Some(phone)
}

/// An address given by both the card and the person's profile is one.
fn distinct(handles: impl Iterator<Item = ContactHandle>) -> Vec<ContactHandle> {
    let mut out: Vec<ContactHandle> = Vec::new();
    for h in handles {
        let same =
            |o: &ContactHandle| o.value == h.value || (h.handle.is_some() && o.handle == h.handle);
        if !out.iter().any(|o| o.medium == h.medium && same(o)) {
            out.push(h);
        }
    }
    out
}

/// What the source calls this one: `work`, `home fax`, or the person's
/// own word. Google spells its own in title case beside the code
/// (`homeFax`, "Home Fax"); a word someone typed is the same in both.
fn which(item: &Value) -> Option<String> {
    let shown = str_of(item, "formattedType").or_else(|| str_of(item, "type"))?;
    let code = str_of(item, "type");
    Some(if code.as_deref() == Some(shown.as_str()) {
        shown
    } else {
        shown.to_lowercase()
    })
}

fn org_parts(organization: &Value) -> Vec<String> {
    ["name", "department"]
        .iter()
        .filter_map(|k| str_of(organization, k))
        .collect()
}

/// Where an organization says someone sits. Its `value` is often only the
/// word "desk", so the building and floor are what place it.
fn location(l: &Value) -> Option<String> {
    let floor = str_of(l, "floor").map(|f| format!("floor {f}"));
    let parts = [
        str_of(l, "value"),
        str_of(l, "buildingId").filter(|b| b != "$$NO_BUILDING$$"),
        floor,
        str_of(l, "floorSection"),
        str_of(l, "deskCode"),
    ];
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// Everything the card says that has no field of its own on the page.
fn details(person: &Value, organization: Option<&Value>) -> Vec<Detail> {
    let mut out: Vec<Detail> = Vec::new();
    for n in items(person, "nicknames") {
        out.extend(str_of(n, "value").map(|v| Detail::new("Nickname", v)));
    }
    for a in items(person, "addresses") {
        out.extend(address(a));
    }
    for o in items(person, "organizations").filter(|o| Some(*o) != organization) {
        let parts: Vec<String> = str_of(o, "title").into_iter().chain(org_parts(o)).collect();
        if !parts.is_empty() {
            out.push(Detail::new("Organization", parts.join(" · ")));
        }
    }
    for b in items(person, "birthdays") {
        let said = date(b).or_else(|| str_of(b, "text"));
        out.extend(said.map(|v| Detail::new("Birthday", v)));
    }
    for e in items(person, "events") {
        out.extend(date(e).map(|v| Detail::new(field_label("Event", which(e).as_deref()), v)));
    }
    for im in items(person, "imClients") {
        let on = str_of(im, "formattedProtocol").or_else(|| str_of(im, "protocol"));
        out.extend(
            str_of(im, "username").map(|v| Detail::new(field_label("IM", on.as_deref()), v)),
        );
    }
    for (field, key, label) in [
        ("occupations", "value", "Occupation"),
        ("relations", "person", "Relation"),
        ("urls", "value", "Website"),
        ("sipAddresses", "value", "SIP"),
        ("calendarUrls", "url", "Calendar"),
        ("externalIds", "value", "ID"),
        ("skills", "value", "Skill"),
        ("interests", "value", "Interest"),
    ] {
        for item in items(person, field) {
            out.extend(
                str_of(item, key)
                    .map(|v| Detail::new(field_label(label, which(item).as_deref()), v)),
            );
        }
    }
    for l in items(person, "locations") {
        out.extend(location(l).map(|v| Detail::new("Location", v)));
    }
    for u in items(person, "userDefined") {
        if let (Some(key), Some(value)) = (str_of(u, "key"), str_of(u, "value")) {
            out.push(Detail::new(key, value));
        }
    }
    let mut seen: Vec<Detail> = Vec::new();
    out.retain(|d| {
        let new = !seen.contains(d);
        seen.push(d.clone());
        new
    });
    out
}

fn address(a: &Value) -> Option<Detail> {
    let parts: Vec<String> = [
        "poBox",
        "extendedAddress",
        "streetAddress",
        "city",
        "region",
        "postalCode",
        "country",
    ]
    .iter()
    .filter_map(|k| str_of(a, k))
    .collect();
    let text = str_of(a, "formattedValue").or_else(|| nonblank(&parts.join(", ")))?;
    Some(Detail::new(
        field_label("Address", which(a).as_deref()),
        text,
    ))
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// Google's date, any part of which may be unknown.
fn date(item: &Value) -> Option<String> {
    let part = |k: &str| {
        item.pointer(&format!("/date/{k}"))
            .and_then(Value::as_u64)
            .filter(|n| *n > 0)
    };
    let month_name = |m: u64| MONTHS.get(m as usize - 1).copied();
    Some(match (part("year"), part("month"), part("day")) {
        (Some(y), Some(m), Some(d)) => format!("{y:04}-{m:02}-{d:02}"),
        (Some(y), Some(m), None) => format!("{y:04}-{m:02}"),
        (Some(y), None, _) => format!("{y:04}"),
        (None, Some(m), Some(d)) => format!("{} {d}", month_name(m)?),
        (None, Some(m), None) => month_name(m)?.to_string(),
        (None, None, _) => return None,
    })
}

fn items<'a>(person: &'a Value, field: &str) -> impl Iterator<Item = &'a Value> {
    person
        .get(field)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filed(ids: &[&str]) -> Value {
        ids.iter()
            .map(|id| {
                json!({"contactGroupMembership":
                    {"contactGroupResourceName": format!("contactGroups/{id}")}})
            })
            .collect()
    }

    fn riker() -> Value {
        json!({
            "names": [
                {"displayName": "Will Riker", "metadata": {"source": {"type": "PROFILE"}}},
                {"displayName": "William Riker", "metadata": {"primary": true}}
            ],
            "nicknames": [{"value": "Number One"}],
            "emailAddresses": [
                {"value": "riker@enterprise.test", "type": "work", "formattedType": "Work"},
                {"value": "Riker@Enterprise.test"},
                {"value": "will@alaska.test", "type": "Cabin", "formattedType": "Cabin"}
            ],
            "phoneNumbers": [
                {"value": "(202) 555-0101", "canonicalForm": "+12025550101",
                 "type": "homeFax", "formattedType": "Home Fax"},
                {"value": "555-0102"}
            ],
            "organizations": [
                {"name": "Starfleet", "department": "Operations", "title": "Commander",
                 "metadata": {"primary": true}},
                {"name": "USS Titan", "title": "Captain"}
            ],
            "addresses": [{"formattedValue": "Deck 8\nUSS Enterprise", "type": "home", "formattedType": "Home"}],
            "birthdays": [{"date": {"month": 8, "day": 19}}],
            "events": [{"date": {"year": 2379, "month": 4, "day": 1}, "type": "anniversary", "formattedType": "Anniversary"}],
            "relations": [{"person": "Deanna Troi", "type": "spouse", "formattedType": "Spouse"}],
            "urls": [{"value": "https://titan.test", "type": "work", "formattedType": "Work"}],
            "locations": [{"value": "desk", "type": "desk", "buildingId": "NCC-1701-D", "floor": "8"},
                {"value": "Ten Forward", "buildingId": "$$NO_BUILDING$$"}],
            "userDefined": [{"key": "Instrument", "value": "Trombone"}],
            "biographies": [{"value": "Plays jazz.\nBeard since 2365.", "contentType": "TEXT_PLAIN"}],
            "memberships": filed(&["5ea9", "myContacts", "starred"])
        })
    }

    #[test]
    fn a_contact_says_everything_google_does() {
        let c = person("people/c1", &riker()).says;
        assert_eq!(c.names, ["William Riker", "Will Riker"]);
        let emails: Vec<(&str, Option<&str>)> = c.handles[..2]
            .iter()
            .map(|e| (e.value.as_str(), e.label.as_deref()))
            .collect();
        assert_eq!(
            emails,
            [
                ("riker@enterprise.test", Some("work")),
                ("will@alaska.test", Some("Cabin")),
            ],
            "one address given twice is one; a word someone typed stays as typed"
        );
        assert_eq!(
            (c.org.as_deref(), c.title.as_deref()),
            (Some("Starfleet — Operations"), Some("Commander"))
        );
        assert_eq!(c.note.as_deref(), Some("Plays jazz.\nBeard since 2365."));
        let groups: Vec<_> = groups_of(&riker()).map(str::to_string).collect();
        assert_eq!(groups, ["contactGroups/5ea9", "contactGroups/starred"]);
        let details: Vec<(&str, &str)> = c
            .details
            .iter()
            .map(|d| (d.label.as_str(), d.value.as_str()))
            .collect();
        assert_eq!(
            details,
            [
                ("Nickname", "Number One"),
                ("Address (home)", "Deck 8\nUSS Enterprise"),
                ("Organization", "Captain · USS Titan"),
                ("Birthday", "August 19"),
                ("Event (anniversary)", "2379-04-01"),
                ("Relation (spouse)", "Deanna Troi"),
                ("Website (work)", "https://titan.test"),
                ("Location", "desk, NCC-1701-D, floor 8"),
                ("Location", "Ten Forward"),
                ("Instrument", "Trombone"),
            ]
        );
    }

    /// A number typed as it is dialled at home keeps its spelling and has
    /// the handle of the number Google reads it as; one Google reads no
    /// number in has none.
    #[test]
    fn a_number_google_reads_in_full_has_a_handle() {
        let c = person("people/c1", &riker()).says;
        let phones: Vec<(&str, Option<&str>, Option<&str>)> = c.handles[2..]
            .iter()
            .map(|p| {
                (
                    p.value.as_str(),
                    p.label.as_deref(),
                    p.handle.as_ref().map(|h| h.as_str()),
                )
            })
            .collect();
        assert_eq!(
            phones,
            [
                ("(202) 555-0101", Some("home fax"), Some("tel:+12025550101")),
                ("555-0102", None, None),
            ]
        );
    }

    #[test]
    fn a_contact_with_no_name_is_called_by_what_it_has() {
        let named = |v: Value| person("people/c9", &v).says.name().map(String::from);
        let email = json!({"emailAddresses": [{"value": "q@continuum.test"}]});
        assert_eq!(named(email).as_deref(), Some("q@continuum.test"));
        let org = json!({"organizations": [{"name": "Starfleet"}]});
        assert_eq!(named(org).as_deref(), Some("Starfleet"));
        assert_eq!(named(json!({})), None);
    }

    #[test]
    fn a_contact_changed_when_its_own_stamp_says() {
        let person = json!({"metadata": {"sources": [{"type": "PROFILE"}, {"type": "CONTACT"}]}});
        let stamps = json!({"sources": [
            {"updateTime": "2026-01-01T00:00:00Z"},
            {"updateTime": "2026-09-01T10:00:00.000001Z"},
        ]});
        let changed = changed_at(&person, stamps);
        assert_eq!(changed.as_deref(), Some("2026-09-01T10:00:00.000001Z"));
    }
}
