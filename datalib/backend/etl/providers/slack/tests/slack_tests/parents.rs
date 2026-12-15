//! Every row a Slack render writes names as its parent a row the same
//! render writes, or none: a row whose parent is missing is lost from the
//! Library tree and from an `under:` search of its workspace.

use std::collections::BTreeSet;

use datalib_etl::progress::Progress;
use datalib_etl_contact_common::render_all;
use datalib_etl_render::inputs::RawRange;
use datalib_etl_render::pages::PageSize;
use datalib_etl_slack::recorded::{
    record_auth, record_conversations, record_users, History, CHANNEL_TYPES,
};
use datalib_etl_slack_render::render::render::{
    containers, directory, people_profile, render_store,
};
use datalib_etl_slack_render::render::{ids, open};
use serde_json::json;

use crate::support::{fetch_into, msg, Tree};

const SOURCE: &str = "slack";

/// Slack lists a person from another organization (a Slack Connect
/// partner) among a workspace's users with their own team's id. Their
/// card was filed under a `People` placed in that other team's
/// workspace, which the render never writes, so `under:` the workspace
/// found one card fewer than `source:`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_parent_is_a_row_the_render_writes() {
    let mut tree = Tree::new();
    tree.out = tree.out.join(SOURCE).join("ingest");
    record_auth(&tree.api).unwrap();
    record_conversations(
        &tree.api,
        CHANNEL_TYPES,
        json!([{"id": "C1", "name": "general", "is_member": true}]),
    )
    .unwrap();
    record_users(
        &tree.api,
        json!([
            {"id": "U1", "team_id": "T1", "name": "picard", "real_name": "Jean-Luc Picard"},
            {"id": "U2", "team_id": "T_ROMULAN", "name": "tomalak", "real_name": "Tomalak"},
        ]),
    )
    .unwrap();
    History::cold("C1")
        .record(&tree.api, json!([msg("1735689600.000100", "Engage.")]))
        .unwrap();
    tree.serve();
    fetch_into(&tree.playback, &tree.out, |o| o).await.unwrap();

    let store = open(&tree.out, RawRange::cold())
        .unwrap()
        .expect("a committed store");
    let mut rows: Vec<(String, Option<String>)> = Vec::new();
    let mut keep = |doc: datalib_etl_render::grid_index::RenderedDocument| {
        rows.extend(doc.rows.into_iter().map(|r| (r.uuid, r.parent_uuid)));
        Ok(())
    };
    render_store(
        &store,
        SOURCE,
        PageSize::DEFAULT,
        &Progress::noop(),
        &mut keep,
        &mut |_| Ok(()),
    )
    .unwrap();
    let nodes = containers(SOURCE, &store.shared, &store.conversations().unwrap());
    let (places, cards) = directory(SOURCE, &store.shared);
    let tomalak = cards
        .iter()
        .find(|c| c.contact.names.iter().any(|n| n == "Tomalak"))
        .expect("a card for everyone listed")
        .doc_uuid
        .clone();
    render_all(
        &people_profile(),
        &cards,
        SOURCE,
        &Progress::noop(),
        &mut keep,
    )
    .unwrap();
    store.close();
    rows.extend(
        nodes
            .into_iter()
            .chain(places)
            .map(|n| (n.uuid, n.parent_uuid)),
    );

    let written: BTreeSet<&str> = rows.iter().map(|(uuid, _)| uuid.as_str()).collect();
    let dangling: Vec<(&str, &str)> = rows
        .iter()
        .filter_map(|(uuid, parent)| Some((uuid.as_str(), parent.as_deref()?)))
        .filter(|(_, parent)| !written.contains(parent))
        .collect();
    assert_eq!(dangling, [], "rows whose parent the render never writes");

    let people = ids::people(SOURCE, "T1").uuid;
    let parent_of = |uuid: &str| rows.iter().find(|(u, _)| u == uuid)?.1.clone();
    assert_eq!(
        parent_of(&tomalak).as_deref(),
        Some(people.as_str()),
        "the partner's card sits in the login workspace's People"
    );
}
