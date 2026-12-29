//! Whatever order a Drive's rows come, change and go in, the nodes are the
//! ones a run from nothing makes: `World` checks that after each change.

use std::collections::BTreeSet;

use datalib_blob_store::ref_address;
use datalib_etl_google_drive::ingest::schema_raw::{full_ddl, image_part, native_part};
use datalib_etl_google_drive::ingest::shape::gzip;
use datalib_etl_google_drive_render::{ids, organize::GoogleDrive};
use datalib_etl_organize_replay::World;
use serde_json::{json, Value};

const LOG: &str = "1Log";
const DECK: &str = "1Deck";
const DOC: &str = "application/vnd.google-apps.document";
const SHEET: &str = "application/vnd.google-apps.spreadsheet";
const SLIDES: &str = "application/vnd.google-apps.presentation";

async fn world() -> World<GoogleDrive> {
    let source = GoogleDrive {
        source_id: "tng".into(),
        files_in: "tng/ingest".into(),
    };
    World::new(source, &full_ddl()).await
}

async fn after(world: &World<GoogleDrive>, change: &[String]) -> BTreeSet<String> {
    let change: Vec<&str> = change.iter().map(String::as_str).collect();
    world.after(&change).await
}

fn page(world: &World<GoogleDrive>, file: &str) -> String {
    world.page(&ids::file("tng", file).uuid)
}

/// `page` says all of `said`, in that order.
fn in_order(page: &str, said: &[&str]) {
    let at: Vec<Option<usize>> = said.iter().map(|text| page.find(text)).collect();
    assert!(
        at.iter().all(Option::is_some) && at.is_sorted(),
        "{said:?} at {at:?} in {page}"
    );
}

fn has(made: &BTreeSet<String>, node: &str) {
    assert!(made.contains(node), "no {node:?} in {made:#?}");
}

fn payload(says: &Value) -> String {
    format!("jsonb('{}')", says.to_string().replace('\'', "''"))
}

fn row(table: &str, says: Value) -> String {
    let id = says["id"].as_str().unwrap();
    let says = payload(&says);
    format!("INSERT OR REPLACE INTO {table} (id, payload) VALUES ('{id}', {says})")
}

fn file(id: &str, name: &str, mime: &str, more: Value) -> String {
    let mut says = json!({"id": id, "name": name, "mimeType": mime,
                          "createdTime": "2364-03-01T08:00:00.000Z",
                          "webViewLink": format!("https://docs.google.com/{id}/edit")});
    let fields = more.as_object().unwrap().clone();
    says.as_object_mut().unwrap().extend(fields);
    row("files", says)
}

fn comment(file: &str, id: &str, at: &str, quote: &str, says: &str) -> String {
    let says = json!({"id": id, "createdTime": at, "content": says,
                      "author": {"displayName": "Geordi La Forge"},
                      "quotedFileContent": {"value": quote}});
    comment_row(file, id, &says)
}

fn comment_row(file: &str, id: &str, says: &Value) -> String {
    let says = payload(says);
    format!(
        "INSERT OR REPLACE INTO comments (id, file_id, payload) \
         VALUES ('{file}#{id}', '{file}', {says})"
    )
}

fn part(capture: &str, name: &str, blake3: Option<&str>) -> String {
    let blake3 = blake3.map_or("NULL".to_string(), |hash| format!("'{hash}'"));
    format!(
        "INSERT OR REPLACE INTO capture_parts (id, owner_id, name, blake3) \
         VALUES ('{capture}#{name}', '{capture}', '{name}', {blake3})"
    )
}

/// The rows of a capture of `file` that has `native` as its content.
async fn capture(
    world: &World<GoogleDrive>,
    file: &str,
    version: i64,
    native: &Value,
) -> [String; 2] {
    let native = gzip(native.to_string().as_bytes()).unwrap();
    let native = world.keep(&native, "application/gzip").await;
    [
        format!(
            "INSERT INTO captures (id, file_id, version) \
             VALUES ('{file}#{version}', '{file}', '{version}')"
        ),
        part(
            &format!("{file}#{version}"),
            &native_part(file),
            Some(&native),
        ),
    ]
}

fn heading(id: Option<&str>, text: &str) -> Value {
    json!({"paragraph": {"elements": [{"textRun": {"content": format!("{text}\n")}}],
                         "paragraphStyle": {"namedStyleType": "HEADING_1", "headingId": id}}})
}

fn para(text: &str) -> Value {
    json!({"paragraph": {"elements": [{"textRun": {"content": format!("{text}\n")}}],
                         "paragraphStyle": {"namedStyleType": "NORMAL_TEXT"}}})
}

fn doc(content: &[Value]) -> Value {
    json!({"tabs": [{"tabProperties": {"tabId": "t.0", "title": "Tab 1"},
                     "documentTab": {"body": {"content": content}}}]})
}

/// The log: a line, then the away team's part.
fn log() -> Value {
    doc(&[
        para("We have reached Farpoint."),
        heading(Some("h.away"), "Away team"),
        para("Phasers on stun."),
        para("Beam down."),
        heading(Some("h.bridge"), "Bridge"),
        para("Engage."),
    ])
}

/// The log, captured, and in no folder.
async fn captured(world: &World<GoogleDrive>) -> Vec<String> {
    let mut rows = vec![file(LOG, "Captain's log", DOC, json!({}))];
    rows.extend(capture(world, LOG, 9, &log()).await);
    rows
}

/// A thread follows the text it was made on, in the heading that has it,
/// and one tied to no text is last, in a group of its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_doc_is_cut_at_its_headings_and_after_the_text_of_each_thread() {
    let world = world().await;
    after(&world, &captured(&world).await).await;
    let change = [
        comment(
            LOG,
            "b",
            "2364-03-02T10:00:00Z",
            "Phasers on stun",
            "Agreed.",
        ),
        comment(
            LOG,
            "a",
            "2364-03-02T11:00:00Z",
            "Phasers on stun",
            "Too low.",
        ),
        comment(LOG, "c", "2364-03-02T09:00:00Z", "since deleted", "Why?"),
    ];
    let made = after(&world, &change).await;
    for node in [
        "Heading Away team < Captain's log",
        "Google Doc Comment Phasers on stun < Away team",
        "Part Beam down. < Away team",
        "Part Comments not tied to the text < Captain's log",
        "Google Doc Comment since deleted < Comments not tied to the text",
    ] {
        has(&made, node);
    }
    let order = [
        "We have reached Farpoint.",
        "# Away team",
        "\nPhasers on stun.",
        "Agreed.",
        "Too low.",
        "\nBeam down.",
        "# Bridge",
        "Engage.",
        "## Comments not tied to the text",
        "Why?",
    ];
    in_order(&page(&world, LOG), &order);

    // A new capture has the text the last one was on, and its headings the
    // other way round; the ninth version is before the tenth.
    let edited = doc(&[
        heading(Some("h.bridge"), "Bridge"),
        para("Engage, since deleted."),
        heading(Some("h.away"), "Away team, revised"),
        para("Phasers on stun."),
    ]);
    let made = after(&world, &capture(&world, LOG, 10, &edited).await).await;
    has(&made, "Google Doc Comment since deleted < Bridge");
    let order = [
        "Engage, since deleted.",
        "Why?",
        "# Away team, revised",
        "Phasers on stun.",
        "Agreed.",
    ];
    let said = page(&world, LOG);
    in_order(&said, &order);
    assert!(!said.contains("not tied to the text"), "{said}");

    let gone = ["DELETE FROM comments".to_string()];
    let made = after(&world, &gone).await;
    assert!(
        !made.iter().any(|node| node.contains("Comment")),
        "{made:#?}"
    );
    assert!(!made.iter().any(|node| node.contains("Part")), "{made:#?}");
}

/// A reply is in the thread, and whoever is signed in is known by the
/// address the files give them.
#[tokio::test(flavor = "multi_thread")]
async fn a_thread_holds_its_replies_and_knows_the_account() {
    let world = world().await;
    let says = json!({"id": "a", "createdTime": "2364-03-02T10:00:00Z", "content": "Warp core?",
        "author": {"displayName": "Jean-Luc Picard", "me": true},
        "replies": [{"id": "r", "createdTime": "2364-03-02T11:00:00Z", "content": "Stable.",
                     "author": {"displayName": "Data"}, "action": "resolve"}]});
    let mut change = captured(&world).await;
    change.push(comment_row(LOG, "a", &says));
    let made = after(&world, &change).await;
    has(
        &made,
        "Google Doc Comment Warp core? < Comments not tied to the text",
    );
    let order = [
        "💬 2 comments",
        "Warp core?",
        "Stable.",
        "resolved the thread",
    ];
    in_order(&page(&world, LOG), &order);
    assert!(!page(&world, LOG).contains("picard@enterprise.test"));

    // Another file names the account, as its last editor.
    let me = json!({"lastModifyingUser": {"me": true, "displayName": "Jean-Luc Picard",
                                          "emailAddress": "picard@enterprise.test"}});
    let made = after(&world, &[file("1Other", "Orders", DOC, me)]).await;
    has(&made, "Contact Jean-Luc Picard < People");
    in_order(
        &page(&world, LOG),
        &["picard@enterprise.test", "Warp core?"],
    );
    let made = after(&world, &["DELETE FROM files WHERE id = '1Other'".into()]).await;
    assert!(
        !made.iter().any(|node| node.contains("People")),
        "{made:#?}"
    );
}

fn folder(id: &str, name: &str, parent: Option<&str>) -> String {
    let parents: Vec<&str> = parent.into_iter().collect();
    row(
        "folders",
        json!({"id": id, "name": name, "parents": parents}),
    )
}

/// A file is in its first folder, under those above it, and filed under the
/// others and those of the shortcuts to it. A folder no document is in is
/// not there.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_in_its_folders_and_a_folder_in_those_above_it() {
    let world = world().await;
    let mut rows = captured(&world).await;
    let shortcut = json!({"parents": ["ready"]});
    rows.extend([
        row(
            "file_parents",
            json!({"id": LOG, "parents": ["logs"], "shortcuts": [shortcut]}),
        ),
        folder("logs", "Logs", Some("bridge")),
        folder("ready", "Ready room", Some("nowhere")),
        folder("empty", "Holodeck", Some("bridge")),
        row("drives", json!({"id": "bridge", "name": "Bridge"})),
    ]);
    let made = after(&world, &rows).await;
    has(&made, "Google Doc Captain's log < Logs");
    has(&made, "Folder Logs < Bridge");
    has(&made, "Captain's log @ Ready room");
    assert!(
        !made.iter().any(|node| node.contains("Holodeck")),
        "{made:#?}"
    );

    // One above it is renamed, and one moves.
    let change = [
        row("drives", json!({"id": "bridge", "name": "Enterprise"})),
        folder("ready", "Ready room", Some("logs")),
    ];
    let made = after(&world, &change).await;
    has(&made, "Folder Logs < Enterprise");
    has(&made, "Folder Ready room < Logs");

    // Two folders each in the other are both at the top.
    after(&world, &[folder("logs", "Logs", Some("ready"))]).await;

    // Moved to a folder that was there all along.
    let change = [row(
        "file_parents",
        json!({"id": LOG, "parents": ["empty"]}),
    )];
    let made = after(&world, &change).await;
    has(&made, "Google Doc Captain's log < Holodeck");
    has(&made, "Folder Holodeck < Enterprise");
    assert!(!made.iter().any(|node| node.contains("Logs")), "{made:#?}");

    // In none, it is where its capture says.
    let own = json!({"parents": ["logs"]});
    let change = [
        "DELETE FROM file_parents".to_string(),
        file(LOG, "Captain's log", DOC, own),
    ];
    let made = after(&world, &change).await;
    has(&made, "Google Doc Captain's log < Logs");
}

/// A Doc whose content the store has lost still has its title and its
/// comments, and says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_doc_whose_text_is_lost_says_so() {
    let world = world().await;
    let mut rows = captured(&world).await;
    rows.push(comment(
        LOG,
        "a",
        "2364-03-02T10:00:00Z",
        "Engage",
        "Agreed.",
    ));
    after(&world, &rows).await;
    let lost = format!("1Log#9#{}", native_part(LOG));
    let lost = format!("UPDATE capture_parts SET blake3 = NULL WHERE id = '{lost}'");
    after(&world, &[lost]).await;
    let order = [
        "Captain's log",
        "The text of this Doc is not in the mirror.",
        "Agreed.",
    ];
    in_order(&page(&world, LOG), &order);
    let problems = world.problems().await;
    assert!(
        problems.iter().any(|p| p.starts_with("blob_missing")),
        "{problems:?}"
    );

    let junk = world.keep(b"not gzip", "application/gzip").await;
    after(&world, &[part("1Log#9", &native_part(LOG), Some(&junk))]).await;
    let problems = world.problems().await;
    assert!(
        problems.iter().any(|p| p.starts_with("undeserializable")),
        "{problems:?}"
    );
}

/// A file of a kind that is not read is no document, and is reported; one
/// that was never captured is only waiting.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_is_no_document() {
    let world = world().await;
    let form = "application/vnd.google-apps.form";
    let change = [
        file("1Form", "Sickbay form", form, json!({})),
        file("1New", "Orders", DOC, json!({})),
    ];
    let made = after(&world, &change).await;
    assert!(
        !made.iter().any(|node| node.starts_with("Google")),
        "{made:#?}"
    );
    let problems = world.problems().await;
    let problems: Vec<&str> = problems.iter().map(String::as_str).collect();
    assert_eq!(problems, ["deliberate_loss of files:1Form"]);
}

/// Headings with no id are no nodes, and one problem says how many.
#[tokio::test(flavor = "multi_thread")]
async fn headings_with_no_heading_id_are_one_problem() {
    let world = world().await;
    let mut rows = vec![file(LOG, "Captain's log", DOC, json!({}))];
    let native = doc(&[heading(None, "Bridge"), heading(None, "Engineering")]);
    rows.extend(capture(&world, LOG, 1, &native).await);
    let made = after(&world, &rows).await;
    assert!(
        !made.iter().any(|node| node.starts_with("Heading")),
        "{made:#?}"
    );
    in_order(&page(&world, LOG), &["# Bridge", "# Engineering"]);
    let problems = world.problems().await;
    assert_eq!(problems.len(), 1, "{problems:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sheets_comments_follow_the_table_they_are_on() {
    let world = world().await;
    let cell = |text: &str| json!({"formattedValue": text});
    let tab = |name: &str, officer: &str| {
        json!({"properties": {"title": name}, "data": [{"rowData": [
            {"values": [cell("Shift"), cell("Officer")]},
            {"values": [cell("Alpha"), cell(officer)]}]}]})
    };
    let native = json!({"sheets": [tab("Bridge", "Riker"), tab("Engineering", "La Forge")]});
    let mut rows = vec![file("1Roster", "Duty roster", SHEET, json!({}))];
    rows.extend(capture(&world, "1Roster", 1, &native).await);
    rows.push(comment(
        "1Roster",
        "a",
        "2364-03-02T10:00:00Z",
        "Riker",
        "On leave.",
    ));
    let made = after(&world, &rows).await;
    has(&made, "Google Sheet Comment Riker < Duty roster");
    let order = [
        "| Shift | Officer |\n| --- | --- |\n| Alpha | Riker |\n",
        "On leave.",
        "# Engineering",
        "| Alpha | La Forge |",
    ];
    in_order(&page(&world, "1Roster"), &order);
}

/// A box of text on a slide; `kind` is the placeholder it fills.
fn text_box(kind: Option<&str>, text: &str) -> Value {
    json!({"shape": {
        "placeholder": kind.map(|k| json!({"type": k})),
        "text": {"textElements": [
            {"paragraphMarker": {}}, {"textRun": {"content": format!("{text}\n")}}]}}})
}

/// A slide is known by its `objectId`: one added above it changes "Slide 2"
/// to "Slide 3" and nothing else.
#[tokio::test(flavor = "multi_thread")]
async fn a_slide_is_a_node_a_comment_made_on_it_is_in() {
    let world = world().await;
    let titled = json!({"objectId": "p1", "pageElements": [
        text_box(Some("TITLE"), "Away team"), text_box(None, "Beam down at 0900.")]});
    let untitled = json!({"objectId": "p2", "pageElements": [text_box(None, "Phasers on stun.")]});
    let odd = json!({"objectId": "p3", "pageElements": [text_box(Some("TITLE"), "?")]});
    let mut rows = vec![file(DECK, "Briefing", SLIDES, json!({}))];
    let native = json!({"slides": [titled, untitled, odd]});
    rows.extend(capture(&world, DECK, 1, &native).await);
    rows.push(comment(
        DECK,
        "a",
        "2364-03-02T10:00:00Z",
        "Phasers on stun.",
        "Agreed.",
    ));
    let made = after(&world, &rows).await;
    for slide in ["Away team", "Slide 2", "?"] {
        has(&made, &format!("Slide {slide} < Briefing"));
    }
    let on = "Google Slides Comment Phasers on stun. <";
    has(&made, &format!("{on} Slide 2"));
    let of_second = format!(
        "data-section-uuid=\"{}\"",
        ids::slide("tng", DECK, "p2").uuid
    );
    in_order(&page(&world, DECK), &["Away team", &of_second, "Agreed."]);

    let added = json!({"objectId": "p9", "pageElements": [text_box(None, "Red alert.")]});
    let native = json!({"slides": [added, titled, untitled, odd]});
    let made = after(&world, &capture(&world, DECK, 2, &native).await).await;
    has(&made, &format!("{on} Slide 3"));
    in_order(&page(&world, DECK), &["Red alert.", &of_second, "Agreed."]);
}

/// Each image is linked by its key in the blob store, and each the store
/// does not hold is a problem of its own, on its slide.
#[tokio::test(flavor = "multi_thread")]
async fn an_image_with_no_bytes_is_said_to_be_missing() {
    let world = world().await;
    let image = |id: &str| json!({"objectId": id, "title": "Farpoint", "image": {}});
    let native = json!({"slides": [{"objectId": "p1", "pageElements":
        [image("i0"), image("i1"), image("i2")]}]});
    let pointer = |i: usize| format!("/slides/0/pageElements/{i}/image/contentUrl");
    let mut rows = vec![file(DECK, "Briefing", SLIDES, json!({}))];
    rows.extend(capture(&world, DECK, 1, &native).await);
    let png = world
        .keep(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR", "image/png")
        .await;
    let held = image_part(DECK, &pointer(0));
    rows.push(part("1Deck#1", &held, Some(&png)));
    rows.push(part("1Deck#1", &image_part(DECK, &pointer(1)), None));
    after(&world, &rows).await;
    let address = ref_address("tng/ingest", "capture_parts", &held);
    let shown = format!("![Farpoint]({address})");
    let order = [shown.as_str(), "*(image not downloaded: Farpoint)*"];
    in_order(&page(&world, DECK), &order);
    let problems = world.problems().await;
    assert!(
        problems.iter().any(|p| p.starts_with("blob_missing")),
        "{problems:?}"
    );
}
