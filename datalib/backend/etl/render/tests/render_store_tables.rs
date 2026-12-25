//! `docs/dev/render_store_tables.md` is generated from the structs that
//! declare a render store's tables: what each table and column holds is the
//! first paragraph of its doc comment. Regenerate with
//! `bazel run //datalib/backend/etl/render:render_store_tables.update`.

use std::collections::BTreeSet;

use datalib_etl::doltlite_raw;
use datalib_etl_render::indexed_markdown::{path_for, IndexedMarkdownStore};
use datalib_schema::{organize_tables as organize, providers::Provider, *};
use datalib_sql::test_sql;

const REL: &str = "docs/dev/render_store_tables.md";

const HEAD: &str = "\
# What a render store's tables hold

<!-- GENERATED from the doc comments of the structs that declare the
     tables (`datalib/backend/schema/src/`). Edit those, then run
     `bazel run //datalib/backend/etl/render:render_store_tables.update` -->

A source's render store is
`<group>/render_markdown/indexed_markdown.doltlite_db`: its documents and
nodes, as its render step wrote them.
[Parse and render](data_architecture_parse_and_render.md#the-render-store)
says how it is written, and [doltlite](doltlite.md) how to open it.

A source may have a few more tables, holding what its nodes look up in one
another. A chat source has some of `organize_messages`, `organize_people`
and `organize_chats`, whose columns are described in `chat-common`'s
`organize.rs`; Calendar has `organize_events`, described in
`calendar_render`'s.
";

type Says = (&'static str, &'static [(&'static str, &'static str)]);

/// The two that no struct declares.
const BY_HAND: &[Says] = &[
    (
        "edge_kinds",
        &[
            ("*", "The word for each number in `edges.kind`."),
            ("kind", "The number."),
            (
                "name",
                "The word: `link` is one drawn between two places, `reply_to` says the first \
                 answers the second.",
            ),
        ],
    ),
    (
        "_datalib_meta",
        &[
            (
                "*",
                "Which version of Datalib last wrote this store, and the shape its tables are in.",
            ),
            (
                "key",
                "The fact's name. `datalib_version`, `git_hash` and `doltlite_version`: the build \
                 that wrote it. `schema_hash` and `index_hash`: hashes of how its tables and \
                 indexes are declared. `schema_version` and `shared_schema_version`: how many \
                 changes of shape it has been through, in its own tables and in those every \
                 store has. `store_kind`: `render`.",
            ),
            ("value", "The fact."),
            ("written_at_utc", "When it last changed, in UTC."),
            ("tz_offset", "The clock's offset from UTC when it did."),
        ],
    ),
];

const NODES: &[&[Says]] = &[
    datalib_nodes::SAYS,
    sections::SAYS,
    folds::SAYS,
    edges::SAYS,
    &[BY_HAND[0]],
    node_filings::SAYS,
    contact_records::SAYS,
    source_photos::SAYS,
    row_images::SAYS,
    problem_nodes::SAYS,
];

const MADE: &[&[Says]] = &[
    node_renders::SAYS,
    kept_documents::SAYS,
    render_cursor::SAYS,
    render_inputs::SAYS,
    &[BY_HAND[1]],
];

const ORGANIZED: &[&[Says]] = &[
    organize::functions::SAYS,
    organize::nodes::SAYS,
    organize::reads::SAYS,
    organize::raw_cursor::SAYS,
    organize::owed::SAYS,
    organize::problems::SAYS,
    organize::shape::SAYS,
];

fn page() -> String {
    let mut out = HEAD.to_string();
    for (part, tables) in [
        ("Nodes and documents", NODES),
        ("How they were made", MADE),
        ("How they were made, for Discord and Calendar", ORGANIZED),
    ] {
        out += &format!("\n## {part}\n");
        for (table, says) in tables.iter().copied().flatten() {
            let (_, about) = says[0];
            out += &format!("\n### `{table}`\n\n{about}\n\n");
            out += "| column | what it holds |\n|---|---|\n";
            for (column, holds) in &says[1..] {
                assert!(!holds.is_empty(), "{table}.{column} has no doc comment");
                out += &format!("| `{column}` | {} |\n", holds.replace('|', "\\|"));
            }
        }
    }
    out
}

fn columns(tables: &[&[Says]]) -> BTreeSet<(String, String)> {
    let tables = tables.iter().copied().flatten();
    let columns = tables.flat_map(|(table, says)| says[1..].iter().map(move |(c, _)| (table, c)));
    columns
        .map(|(t, c)| (t.to_string(), c.to_string()))
        .collect()
}

#[test]
fn the_page_is_generated_from_the_structs() {
    let fresh = page();
    if std::env::var("INSTA_UPDATE").as_deref() == Ok("always") {
        let root = std::env::var("INSTA_WORKSPACE_ROOT").unwrap_or_else(|_| ".".into());
        let path = std::path::Path::new(&root).join(REL);
        std::fs::write(&path, fresh).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
        return;
    }
    let runfiles = runfiles::Runfiles::create().expect("runfiles tree");
    let path = runfiles.rlocation(format!("_main/{REL}")).unwrap();
    let on_disk = std::fs::read_to_string(&path).unwrap();
    assert!(
        on_disk == fresh,
        "{REL} is out of date with the structs; \
         run `bazel run //datalib/backend/etl/render:render_store_tables.update`"
    );
}

#[test]
fn the_page_has_every_table_and_column_of_a_store_and_no_other() {
    let dir = tempfile::tempdir().unwrap();
    let tree = dir.path().join("enterprise/render_markdown");
    IndexedMarkdownStore::open(&tree, Provider::Test)
        .unwrap()
        .close();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (held, facts): (Vec<(String, String)>, Vec<String>) = runtime.block_on(async {
        let store = doltlite_raw::open_reader(&path_for(&tree), None).await;
        let store = store.unwrap().unwrap();
        let held = test_sql!(
            "SELECT m.name, p.name FROM sqlite_master m, pragma_table_info(m.name) p \
              WHERE m.type = 'table'"
        )
        .query_as()
        .fetch_all(store.pool())
        .await;
        let facts = test_sql!("SELECT key FROM _datalib_meta")
            .query_scalar()
            .fetch_all(store.pool())
            .await;
        store.close().await;
        (held.unwrap(), facts.unwrap())
    });
    assert!(facts.contains(&"datalib_version".to_string()));
    for fact in facts {
        assert!(page().contains(&format!("`{fact}`")), "{fact} is not named");
    }
    let mut said = columns(NODES);
    said.extend(columns(MADE));
    assert_eq!(said, held.into_iter().collect());
}

/// `etl/organize` makes its tables from this one list.
#[test]
fn the_page_has_every_organize_table() {
    let made = organize::ddl().chain([organize::shape::DDL[0].1]);
    let made = made.filter_map(|ddl| ddl.strip_prefix("CREATE TABLE IF NOT EXISTS "));
    let made: BTreeSet<&str> = made.map(|ddl| ddl.split(' ').next().unwrap()).collect();
    let said = ORGANIZED.iter().copied().flatten().map(|(table, _)| *table);
    assert_eq!(said.collect::<BTreeSet<_>>(), made);
}
