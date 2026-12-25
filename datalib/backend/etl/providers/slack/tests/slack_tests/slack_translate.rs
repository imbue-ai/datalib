//! Golden test for `slack::render` against the checked-in TNG-themed
//! fixture under `tests/fixtures/slack_api`. Locks in the datalib_nodes
//! projection — UUID derivation, thread grouping, dedup, mention
//! resolution.

use datalib_etl_slack_render::ids::{self, ts_to_iso, ts_to_ms};

use crate::support::organize_first_capture;

#[test]
fn ts_to_iso_round_trips_microseconds() {
    let iso = ts_to_iso("12604000100.000100").expect("a well-formed ts parses");
    assert!(iso.ends_with("+00:00"), "got {iso:?}");
    assert!(iso.contains(".000100"), "got {iso:?}");
}

/// A `ts` we cannot read must come back as `None`, never as the epoch.
/// This is the assertion that would have caught the original bug: the
/// old parser answered every one of these with
/// `1970-01-01T00:00:00.000000+00:00`, which is indistinguishable in the
/// grid from a real 1970 message.
#[test]
fn unparseable_ts_yields_none_not_the_epoch() {
    for bad in ["", "not-a-ts", "abc.123", "1728499573.xyz", "  ", "."] {
        assert_eq!(
            ts_to_iso(bad),
            None,
            "ts_to_iso({bad:?}) fabricated a stamp"
        );
        assert_eq!(ts_to_ms(bad), None, "ts_to_ms({bad:?}) fabricated a stamp");
    }
    // A real ts still parses, and the two helpers agree on the instant.
    assert_eq!(ts_to_ms("12604000100.000100"), Some(12_604_000_100_000));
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
