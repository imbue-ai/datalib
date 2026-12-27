//! Whatever order the files of a folder of notes come, change and go in,
//! the nodes are the ones a run from nothing makes: `World` checks that
//! after each change.

use datalib_etl::blob_cas::blake3_hex;
use datalib_etl_markdown::ingest::schema_raw::{full_ddl, MarkdownAttachmentRow};
use datalib_etl_markdown_render::headings::{section_id, HeadingKey, NoteKey};
use datalib_etl_markdown_render::{note::note_id, organize::Markdown};
use datalib_etl_organize_replay::World;

const LOG: &str = "Captain's log.md";
const CORE: &str = "Bridge/Warp core.md";

async fn world() -> World<Markdown> {
    let source = Markdown {
        source_id: "notes".into(),
        files_in: "notes/ingest".into(),
    };
    World::new(source, &full_ddl()).await
}

fn quoted(text: &str) -> String {
    text.replace('\'', "''")
}

fn note(path: &str, text: &str) -> String {
    let (path, text) = (quoted(path), quoted(text));
    format!(
        "INSERT OR REPLACE INTO markdown_files (id, blake3, size_bytes, modified_at, text) \
         VALUES ('{path}', 'ab', 1, '2364-04-13T15:45:00Z', '{text}')"
    )
}

fn no_note(path: &str) -> String {
    format!("DELETE FROM markdown_files WHERE id = '{}'", quoted(path))
}

fn picture(path: &str, bytes: &str) -> String {
    let blake3 = blake3_hex(bytes.as_bytes());
    let row = MarkdownAttachmentRow::new(path, blake3.clone());
    format!(
        "INSERT OR REPLACE INTO markdown_attachments (id, owner_id, name, blake3) \
         VALUES ('{}', '{}', '{}', '{blake3}')",
        row.id, row.owner_id, row.name
    )
}

fn page(world: &World<Markdown>, path: &str) -> String {
    world.page(&note_id("notes", NoteKey::Path(path)).uuid)
}

fn to_note(shown: &str, key: NoteKey<'_>) -> String {
    let uuid = note_id("notes", key).uuid;
    format!("[{shown}](<datalib:node/{uuid}>)")
}

fn to_heading(shown: &str, note: NoteKey<'_>, heading: HeadingKey<'_>) -> String {
    let uuid = section_id("notes", note, heading).uuid;
    format!("[{shown}](<datalib:node/{uuid}>)")
}

/// A link goes to the nearest file of its name, so it moves when a nearer
/// one comes, and back when that goes.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_goes_where_the_files_there_are_say() {
    let world = world().await;
    let log = "Bridge/Log.md";
    world.after(&[&note(log, "Bound for [[Deneb IV]].")]).await;
    assert!(page(&world, log).contains("Bound for [[Deneb IV]]"));

    let far = "Planets/Far/Deneb IV.md";
    world.after(&[&note(far, "Farpoint.")]).await;
    let link = to_note("Deneb IV", NoteKey::Path(far));
    assert!(page(&world, log).contains(&link), "{}", page(&world, log));

    let near = "Bridge/deneb iv.markdown";
    world.after(&[&note(near, "Notes on it.")]).await;
    let link = to_note("Deneb IV", NoteKey::Path(near));
    assert!(page(&world, log).contains(&link), "{}", page(&world, log));

    world.after(&[&no_note(near), &no_note(far)]).await;
    assert!(page(&world, log).contains("Bound for [[Deneb IV]]"));
}

/// A note carries each picture it shows by what its bytes are kept under,
/// which `World` compares: a new picture at the same path is another.
#[tokio::test(flavor = "multi_thread")]
async fn a_picture_that_changes_changes_the_notes_that_show_it() {
    let world = world().await;
    let shown = "/data/notes/ingest/ref/markdown_attachments/Attachments%2Fspot.png";
    world.after(&[&note(LOG, "![[spot.png]]")]).await;
    assert!(!page(&world, LOG).contains(shown));
    for bytes in ["asleep", "awake"] {
        world
            .after(&[&picture("Attachments/spot.png", bytes)])
            .await;
        assert!(page(&world, LOG).contains(shown), "{}", page(&world, LOG));
    }
    world.after(&["DELETE FROM markdown_attachments"]).await;
    assert!(!page(&world, LOG).contains(shown));
}

/// An `id:` a note gives, or a heading's line, is what a link to it names,
/// from when it is written to when it is not.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_names_a_note_and_a_heading_by_the_ids_they_give() {
    let world = world().await;
    let log = "[[Warp core]] [[Warp core#Diagnostics]] [[Warp core#^diag]]";
    let by_path = NoteKey::Path(CORE);
    let key = HeadingKey::Text {
        key: "diagnostics",
        nth: 1,
    };
    let plain = [
        to_note("Warp core", by_path),
        to_heading("Warp core > Diagnostics", by_path, key),
        to_note("Warp core > ^diag", by_path),
    ];
    world
        .after(&[&note(LOG, log), &note(CORE, "## Diagnostics\n\nAligned.")])
        .await;
    assert!(page(&world, LOG).contains(&plain.join(" ")));

    let given = "---\nid: warp-core\n---\n## Diagnostics {#diag}\n\nAligned.";
    world.after(&[&note(CORE, given)]).await;
    let (by_id, diag) = (NoteKey::Id("warp-core"), HeadingKey::Id("diag"));
    let ids = [
        to_note("Warp core", by_id),
        to_heading("Warp core > Diagnostics", by_id, diag),
        to_heading("Warp core > ^diag", by_id, diag),
    ];
    let shown = page(&world, LOG);
    assert!(shown.contains(&ids.join(" ")), "{shown}");

    world.after(&[&note(CORE, "## Diagnostics")]).await;
    assert!(page(&world, LOG).contains(&plain.join(" ")));
}

/// The first note by path that gives an id has it; the next is known by
/// its path, with a problem saying so, until the first is gone.
#[tokio::test(flavor = "multi_thread")]
async fn an_id_two_notes_give_is_the_firsts() {
    let world = world().await;
    let text = "---\nid: warp-core\n---\nHolding at 98%.";
    let second = "Engineering/Core.md";
    world
        .after(&[&note(second, text), &note(LOG, "[[Core]]")])
        .await;
    let by_id = to_note("Core", NoteKey::Id("warp-core"));
    assert!(page(&world, LOG).contains(&by_id));
    assert!(world.problems().await.is_empty());

    world.after(&[&note(CORE, text)]).await;
    let by_path = to_note("Core", NoteKey::Path(second));
    assert!(
        page(&world, LOG).contains(&by_path),
        "{}",
        page(&world, LOG)
    );
    let uuid = note_id("notes", NoteKey::Path(second)).uuid;
    let said = format!("ignored of {uuid}");
    assert_eq!(world.problems().await, [said].into());

    world.after(&[&no_note(CORE)]).await;
    assert!(page(&world, LOG).contains(&by_id));
    assert!(world.problems().await.is_empty());
}

/// A folder is there while a note is in it, at any depth, whatever
/// pictures are in it.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_is_one_a_note_is_in() {
    let world = world().await;
    let first = note("Crew/Away team/Data.md", "# Data\n\n## Spot\n\nHis cat.");
    let made = world
        .after(&[
            &first,
            &note(LOG, ""),
            &picture("Attachments/spot.png", "asleep"),
        ])
        .await;
    let wanted = [
        "Folder Away team < Crew",
        "Folder Crew",
        "Heading Data < Data",
        "Heading Spot < Data",
        "Note Captain's log",
        "Note Data < Away team",
    ];
    assert_eq!(made, wanted.map(String::from).into());
    let made = world.after(&[&no_note("Crew/Away team/Data.md")]).await;
    assert_eq!(made, ["Note Captain's log".to_string()].into());
}

/// A new root moves every note's link to its file and nothing on its page.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_moves_changes_no_page() {
    let world = world().await;
    let root = |path: &str| {
        format!("INSERT OR REPLACE INTO markdown_scan_meta (id, root) VALUES ('notes', '{path}')")
    };
    world.after(&[&note(LOG, "Holding."), &root("/ship")]).await;
    let before = page(&world, LOG);
    world.after(&[&root("/drydock")]).await;
    assert_eq!(page(&world, LOG), before);
}

/// A picture that moves to another name is no longer where the notes that
/// showed it look, though the raw store may keep it in the same row.
#[tokio::test(flavor = "multi_thread")]
async fn a_picture_that_moves_changes_the_notes_that_showed_it() {
    let world = world().await;
    let shows = note(LOG, "# Spot\n\n![[spot.png]]\n");
    world.after(&[&shows, &picture("spot.png", "cat")]).await;
    let shown = page(&world, LOG);
    let moves = "UPDATE markdown_attachments SET name = name || '~'";
    world.after(&[moves]).await;
    assert_ne!(page(&world, LOG), shown);
}

/// A note kept after its file was deleted is what a link goes to only where
/// no other has its name, and gives up an id another gives.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_note_gives_way_to_one_that_is_there() {
    let world = world().await;
    let (old, new) = ("Bridge/Core.md", "Engineering/Core.md");
    let text = "---\nid: core\n---\nHolding.";
    let mark = format!(
        "INSERT INTO markdown_deleted_files (id, blake3, deleted_at_utc, tz_offset) \
         VALUES ('{old}', 'ab', '2364-04-13T15:45:00.000000+00:00', '-07:00')"
    );
    world
        .after(&[&note(old, text), &note("Bridge/Log.md", "[[Core]]")])
        .await;
    let by_id = to_note("Core", NoteKey::Id("core"));
    assert!(page(&world, "Bridge/Log.md").contains(&by_id));

    world.after(&[&mark]).await;
    assert!(page(&world, "Bridge/Log.md").contains(&by_id));
    let kept = world.page(&note_id("notes", NoteKey::Id("core")).uuid);
    assert!(kept.contains("was deleted from its folder"), "{kept}");

    world.after(&[&note(new, "Moved, and rewritten.")]).await;
    let to_new = to_note("Core", NoteKey::Path(new));
    let log = page(&world, "Bridge/Log.md");
    assert!(log.contains(&to_new), "{log}");

    world.after(&[&note(new, text)]).await;
    let holds = world.page(&note_id("notes", NoteKey::Id("core")).uuid);
    assert!(!holds.contains("was deleted from its folder"), "{holds}");
    assert!(page(&world, old).contains("was deleted from its folder"));
}
