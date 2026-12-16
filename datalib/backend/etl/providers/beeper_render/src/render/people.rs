//! Beeper's directory: a card under `People` for everyone in a room this
//! source renders, by the handle the rest of Datalib shares, with their
//! avatar where the app had cached it and the blob store holds it.

use std::collections::HashMap;

use anyhow::{Context, Result};
use datalib_contact_schema::{is_drawable_photo, ContactKind, NormalizedContact, Photo};
use datalib_etl::blob_cas;
use datalib_etl_beeper::ingest::MEDIA_FILES;
use datalib_etl_contact_common::{people_node, ContactDoc, ContactRenderProfile};
use datalib_etl_render::photo;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::providers::Provider;

use super::ids;
use super::parse::{Person, IDENTIFIERS};
use super::render::{block_on, RENDER_VERSION};

/// What the directory reads, whole: who is in each room, the numbers and
/// addresses Beeper lists for them, the rooms (a Slack room says which
/// Slack user the account is there), and the cached avatars.
pub const PEOPLE_READ: &[&str] = &["participants", IDENTIFIERS, "threads", MEDIA_FILES];

pub const SOURCE_LABEL: &str = "Beeper";

/// The source's `People`, and a card there for each person with a
/// handle in [`ParsedBeeper::directory`](super::parse::ParsedBeeper),
/// the account's own marked as the account. Two Matrix ids that share a
/// first handle are one card.
pub fn directory(
    source_id: &str,
    people: &[Person],
    raw_db_path: &std::path::Path,
) -> Result<(Vec<DataNodeRow>, Vec<ContactDoc>)> {
    let cas = block_on(blob_cas::BlobCas::open_for_render(raw_db_path))
        .with_context(|| format!("open the blob store beside {}", raw_db_path.display()))?;
    let avatars = match &cas {
        Some(cas) => block_on(avatars(people, cas)),
        None => Ok(HashMap::new()),
    };
    // Closed, not dropped: the next open of this store is a second
    // connection until this one is actually gone.
    if let Some(cas) = cas {
        block_on(cas.close());
    }
    let avatars = avatars?;
    let mut contacts: Vec<NormalizedContact> = Vec::new();
    for c in people
        .iter()
        .filter_map(|p| contact(source_id, p, &avatars))
    {
        match contacts.iter_mut().find(|held| held.key == c.key) {
            None => contacts.push(c),
            Some(held) => {
                for name in c.names {
                    if !held.names.contains(&name) {
                        held.names.push(name);
                    }
                }
                for handle in c.handles {
                    if !held.handles.contains(&handle) {
                        held.handles.push(handle);
                    }
                }
                held.photo = held.photo.take().or(c.photo);
                held.account |= c.account;
            }
        }
    }
    let place = people_node(source_id, ids::people(source_id).uuid);
    let cards = contacts
        .into_iter()
        .map(|contact| ContactDoc {
            differs_in: Vec::new(),
            doc_uuid: ids::user(source_id, &contact.key).uuid,
            contact,
            group_label: "People".to_string(),
            address_book: Some(place.clone()),
            groups: Vec::new(),
            member_handles: Vec::new(),
            upstream_account: None,
            inputs: Vec::new(),
            problems: Vec::new(),
        })
        .collect();
    Ok((vec![place], cards))
}

pub fn people_profile() -> ContactRenderProfile {
    ContactRenderProfile {
        provider: Provider::Beeper,
        source_label: SOURCE_LABEL.to_string(),
        contact_kind: datalib_etl_contact_common::kinds::CONTACT,
        contact_entity_kind: ids::KIND_USER,
        render_version: RENDER_VERSION,
    }
}

/// The person as Beeper knows them, for a person with a handle: their
/// names, every number and address it lists, and their avatar.
fn contact(
    source_id: &str,
    p: &Person,
    avatars: &HashMap<String, Photo>,
) -> Option<NormalizedContact> {
    let handle = p.handle.as_ref()?;
    let mut c = NormalizedContact::new(source_id, handle.as_str(), ContactKind::Person);
    c.names = p.names.clone();
    c.handles = p.handles.clone();
    c.photo = p
        .avatar
        .as_ref()
        .and_then(|(path, _)| avatars.get(path))
        .cloned();
    c.account = p.is_self;
    Some(c)
}

/// Each person's avatar the blob store holds as an image, by its path,
/// linked by its key: the type is the store's, which the download took
/// from the bytes, since the app caches avatars under names with no
/// extension. One the store lacks is left out, so no page draws it.
async fn avatars(people: &[Person], cas: &blob_cas::BlobCas) -> Result<HashMap<String, Photo>> {
    let avatars: Vec<&(String, String)> = people.iter().filter_map(|p| p.avatar.as_ref()).collect();
    let mut wanted: Vec<&str> = avatars.iter().map(|(_, hash)| hash.as_str()).collect();
    wanted.sort_unstable();
    wanted.dedup();
    let held: HashMap<String, blob_cas::Described> = cas
        .describe_many(&wanted)
        .await?
        .into_iter()
        .filter(|(_, held)| held.content_type.as_deref().is_some_and(is_drawable_photo))
        .collect();
    Ok(avatars
        .into_iter()
        .filter_map(|(path, hash)| {
            let held = held.get(hash)?;
            Some((
                path.clone(),
                photo::keyed(cas.step(), MEDIA_FILES, path, held),
            ))
        })
        .collect())
}
