//! Golden test for `slack::render` against the TNG fixture.

use std::collections::BTreeMap;

use datalib_etl_slack_render::ids;
use insta::{assert_json_snapshot, assert_snapshot};
use serde_json::Value;

use crate::support::organize_first_capture;

fn field<'a>(node: &'a Value, column: &str) -> Option<&'a str> {
    node.get(column).and_then(Value::as_str)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn renders_tng_fixture() {
    let (_tree, slack) = organize_first_capture().await;
    let nodes = slack.nodes().await;
    let threads = nodes
        .iter()
        .filter(|n| field(n, "kind") == Some("Slack Thread"));
    let md_tree: BTreeMap<&str, String> = threads
        .filter_map(|n| field(n, "uuid"))
        .map(|uuid| (uuid, slack.page(uuid)))
        .collect();
    // 7 channel threads + 5 DM threads (two 1:1 DMs and a group DM;
    // each standalone message is its own thread).
    assert_eq!(md_tree.len(), 12);

    let mut bundle = String::new();
    for (uuid, body) in &md_tree {
        bundle.push_str("=== ");
        bundle.push_str(uuid);
        bundle.push_str(" ===\n");
        bundle.push_str(body);
        bundle.push('\n');
    }
    assert_snapshot!("tng_md_tree", bundle);

    // Every forward, preview, card and block the fixture holds is drawn
    // (in the snapshot above) but three: the away team's call, Worf's
    // attachment of buttons alone, and the roster's input box. Each
    // message holding one says so.
    let mut not_shown: Vec<(&str, String)> = Vec::new();
    for (uuid, page) in &md_tree {
        let parts = page
            .lines()
            .filter_map(|l| l.strip_prefix("*Not shown here: ")?.strip_suffix(".*"));
        not_shown.extend(parts.map(|part| (*uuid, part.to_string())));
    }
    not_shown.sort();
    let thread = |channel, ts| ids::thread("slack_api", "T_NCC1701D", channel, ts).uuid;
    let call = thread("G_AWAYTEAM", "12604000904.000904");
    let buttons = thread("G_AWAYTEAM", "12604000903.000903");
    let roster = thread("D_RIKER", "12604000901.000901");
    let mut expected = vec![
        (call.as_str(), "call block".to_string()),
        (
            buttons.as_str(),
            "attachment with nothing to show".to_string(),
        ),
        (roster.as_str(), "input block".to_string()),
    ];
    expected.sort();
    assert_eq!(not_shown, expected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn renders_tng_fixture_datalib_nodes() {
    let (_tree, slack) = organize_first_capture().await;
    let rows = slack.nodes().await;

    let picard_root_uuid =
        ids::message("slack_api", "T_NCC1701D", "C_BRIDGE", "12604000100.000100").uuid;
    let picard_thread_uuid =
        ids::thread("slack_api", "T_NCC1701D", "C_BRIDGE", "12604000100.000100").uuid;

    // The thread-level row: stable thread uuid, channel, permalink in
    // source_url, title text preserved as name.
    let thread_row = rows
        .iter()
        .find(|r| {
            field(r, "kind") == Some("Slack Thread")
                && field(r, "document_uuid") == Some(picard_thread_uuid.as_str())
        })
        .expect("Picard thread row");
    assert_eq!(field(thread_row, "uuid"), Some(picard_thread_uuid.as_str()));
    // A thread is named for its first line.
    assert_eq!(field(thread_row, "name"), Some("Mr. Data, status report."));
    // On the workspace's own host, which `auth.test` named: a bare
    // slack.com link opens in whichever workspace the browser is in.
    assert_eq!(
        field(thread_row, "source_url"),
        Some("https://enterprise-d.slack.com/archives/C_BRIDGE/p12604000100000100")
    );

    // The root message row keeps its own message uuid.
    let root_msg = rows
        .iter()
        .find(|r| {
            field(r, "kind") == Some("Slack Message")
                && field(r, "uuid") == Some(picard_root_uuid.as_str())
        })
        .expect("Picard root message row");
    assert_ne!(field(root_msg, "uuid"), Some(picard_thread_uuid.as_str()));
    assert_eq!(
        field(root_msg, "source_url"),
        Some("https://enterprise-d.slack.com/archives/C_BRIDGE/p12604000100000100")
    );
    let reply_uuid = ids::message("slack_api", "T_NCC1701D", "C_BRIDGE", "12604000200.000200").uuid;
    let reply = rows
        .iter()
        .find(|r| field(r, "uuid") == Some(reply_uuid.as_str()))
        .expect("the thread's first reply row");
    assert_eq!(
        field(reply, "source_url"),
        Some(
            "https://enterprise-d.slack.com/archives/C_BRIDGE/p12604000200000200\
             ?thread_ts=12604000100.000100&cid=C_BRIDGE"
        )
    );

    assert_json_snapshot!("tng_datalib_nodes", rows);
}
