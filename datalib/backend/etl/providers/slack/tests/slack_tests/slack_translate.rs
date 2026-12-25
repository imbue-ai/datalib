//! Golden test for `slack::render` against the checked-in TNG-themed
//! fixture under `tests/fixtures/slack_api`. Locks in the datalib_nodes
//! projection — UUID derivation, thread grouping, dedup, mention
//! resolution.

use datalib_etl_slack_render::ids::{self, ts_to_ms};

use crate::support::organize_first_capture;

/// A `ts` that cannot be read is `None`, never the epoch: that is
/// indistinguishable in the grid from a real 1970 message.
#[test]
fn unparseable_ts_yields_none_not_the_epoch() {
    for bad in ["", "not-a-ts", "abc.123", "1728499573.xyz", "  ", "."] {
        assert_eq!(ts_to_ms(bad), None, "ts_to_ms({bad:?}) fabricated a stamp");
    }
    assert_eq!(ts_to_ms("12604000100.123456"), Some(12_604_000_100_123));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_two_calls_answered_is_one_node() {
    let (_tree, slack) = organize_first_capture().await;
    let nodes = slack.nodes().await;
    let nodes_of = |ts: &str| {
        let uuid = ids::message("slack_api", "T_NCC1701D", "C_BRIDGE", ts).uuid;
        nodes.iter().filter(|n| n["uuid"] == uuid.as_str()).count()
    };
    // Worf's "I recommend raising shields" appears in two run files of
    // conversations.history, and Picard's thread root in both history
    // and replies: each is one row.
    assert_eq!(nodes_of("12604000400.000400"), 1, "Worf's message");
    assert_eq!(nodes_of("12604000100.000100"), 1, "Picard's thread root");
}
