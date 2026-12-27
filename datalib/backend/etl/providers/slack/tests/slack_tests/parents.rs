//! Every row a Slack render writes names as its parent a row the same
//! render writes, or none: a row whose parent is missing is lost from the
//! Library tree and from an `under:` search of its workspace.

use std::collections::BTreeSet;

use datalib_etl_slack::recorded::{
    record_auth, record_conversations, record_users, History, CHANNEL_TYPES,
};
use datalib_etl_slack_render::ids;
use serde_json::{json, Value};

use crate::support::{fetch_into, msg, Organized, Tree};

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

    let slack = Organized::of(&tree.out, SOURCE);
    slack.bring_up_to_date().await;
    let nodes = slack.nodes().await;
    let uuid_of = |n: &'_ Value, column: &str| n.get(column)?.as_str().map(str::to_string);
    let written: BTreeSet<String> = nodes.iter().filter_map(|n| uuid_of(n, "uuid")).collect();
    let parents = nodes.iter().filter_map(|n| uuid_of(n, "parent_uuid"));
    let dangling: Vec<String> = parents.filter(|p| !written.contains(p)).collect();
    assert_eq!(dangling, [""; 0], "parents the render never writes");

    let people = ids::people(SOURCE, "T1").uuid;
    let tomalak = nodes
        .iter()
        .find(|n| n.get("name") == Some(&json!("Tomalak")));
    let tomalak = tomalak.expect("a card for everyone listed");
    assert_eq!(
        uuid_of(tomalak, "parent_uuid").as_deref(),
        Some(people.as_str()),
        "the partner's card sits in the login workspace's People"
    );
}
