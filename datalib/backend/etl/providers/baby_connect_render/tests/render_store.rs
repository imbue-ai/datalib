//! What Baby Connect's raw rows come to, and that a change to them builds
//! what a run from nothing would.

use datalib_etl_baby_connect::ingest::schema_raw::full_ddl;
use datalib_etl_baby_connect_render::ids;
use datalib_etl_baby_connect_render::organize::BabyConnect;
use datalib_etl_organize_replay::World;

fn put(table: &str, id: &str, payload: &str) -> String {
    let payload = payload.replace('\'', "''");
    format!("INSERT OR REPLACE INTO {table} (id, payload) VALUES ('{id}', jsonb('{payload}'))")
}

/// A child is one document holding all their entries, across months, in
/// time order; the child is its one place, and each day is a node in it
/// holding that day's entries.
#[tokio::test(flavor = "multi_thread")]
async fn a_child_holds_their_entries_by_day_with_their_notes() {
    let zone = Some("America/Los_Angeles".to_string());
    let source = BabyConnect::new("bc".to_string(), zone);
    let world = World::new(source, &full_ddl()).await;
    let page = ids::kid("bc", "11").uuid;

    let tree = world
        .after(&[
            &put("entries", "2", r#"{"Kid": 11, "Pdt": 481013, "Utm": 905, "Cat": 2600, "By": 7,
                "Txt": "Diary", "n": "He grabbed Jack's finger.\nJack says he has an engineer's grip."}"#),
            &put("entries", "1", r#"{"Kid": "11", "Pdt": 481012, "Utm": 210, "Cat": 352, "By": 7,
                "Txt": "Wesley nursed (left) for 15 min"}"#),
            &put("entries", "3", r#"{"Kid": 12, "Pdt": 481012, "Utm": 300, "Cat": 402, "By": 7,
                "Txt": "Another child's diaper"}"#),
        ])
        .await;
    assert!(tree.contains("Child Child 11"), "{tree:?}");
    assert!(world.page(&page).contains("Baby Connect user 7"));

    let tree = world
        .after(&[
            &put("kids", "11", r#"{"Name": "Wesley", "BDay": "10/12/2048"}"#),
            &put(
                "users",
                "7",
                r#"{"Name": "Beverly Crusher", "Email": "beverly@enterprise.test"}"#,
            ),
            &put(
                "entries",
                "4",
                r#"{"Kid": 11, "Pdt": 481104, "Utm": 800, "Cat": 2600, "By": 7,
                "Txt": "Diary", "n": "First word: warp."}"#,
            ),
            &put(
                "entries",
                "5",
                r#"{"Kid": 11, "Pdt": 481013, "Utm": 830, "Cat": 2600}"#,
            ),
            &put("entries", "6", r#"{"Kid": 11, "Txt": "No date"}"#),
        ])
        .await;
    for node in [
        "Child Wesley",
        "Part 2048-10-12 < Wesley",
        "Part 2048-11-04 < Wesley",
        "Part Undated < Wesley",
        "Nursing 1 < 2048-10-12",
        "Diary 5 < 2048-10-13",
        "Entry 6 < Undated",
    ] {
        assert!(tree.contains(node), "no {node} in {tree:?}");
    }
    let md = world.page(&page);
    let at = |said: &str| md.find(said).unwrap_or_else(|| panic!("no {said} in {md}"));
    let order = ["No date", "nursed", "T08:30:00", "grabbed", "First word"].map(at);
    assert!(order.is_sorted(), "{order:?} in {md}");
    at("> Jack says he has an engineer's grip.");
    at("2048-10-12T02:10:00-07:00");
    at("Beverly Crusher");
    assert!(!md.contains("Another child"), "{md}");
    assert!(world.problems().await.is_empty());

    // The last entry of a day takes the day with it, and the last of a
    // child the child.
    let tree = world
        .after(&["DELETE FROM entries WHERE id IN ('3', '4')"])
        .await;
    assert!(!tree.iter().any(|n| n.contains("2048-11-04")), "{tree:?}");
    assert!(!tree.contains("Child Child 12"), "{tree:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_child_with_no_zone_says_their_times_are_read_as_utc() {
    let source = BabyConnect::new("bc".to_string(), None);
    let world = World::new(source, &full_ddl()).await;
    let entry = put("entries", "1", r#"{"Kid": 11, "Pdt": 481012, "Utm": 210}"#);
    world.after(&[&entry]).await;
    let md = world.page(&ids::kid("bc", "11").uuid);
    assert!(
        md.contains("read as UTC") && md.contains("2048-10-12T02:10:00Z"),
        "{md}"
    );
    let of = format!("deliberate_loss of {}", ids::kid("bc", "11").uuid);
    assert_eq!(world.problems().await, [of].into());
}
