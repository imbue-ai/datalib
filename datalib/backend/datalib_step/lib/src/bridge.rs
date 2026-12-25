//! A made-up source for the step's own tests: chats, and the messages in
//! them.

use std::path::Path;

use anyhow::Result;
use async_trait::async_trait;
use datalib_etl::doltlite_raw;
use datalib_etl_organize::{text, Function, NodeParts, Output, Reader, Source, Table, Units};
use datalib_etl_render::node_parts::DocumentFacts;
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::section::Section;
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::kinds::Kind;
use datalib_schema::providers::Provider;
use datalib_sql::{test_sql_id, Sql};

use crate::render::RenderSource;

static MESSAGES: Table = Table {
    name: "messages",
    key: "id",
    columns: &[text("chat_id"), text("says")],
};

fn row(chat: &str, uuid: &str, words: &str) -> DatalibNode {
    DatalibNode::builder()
        .uuid(uuid)
        .kind(Kind::new("Test"))
        .provider(Provider::Test)
        .source_label("Test")
        .words(words)
        .document_uuid(Some(chat.to_string()))
        .parent_uuid((chat != uuid).then(|| chat.to_string()))
        .is_document(chat == uuid)
        .item_count(Some(1))
        .build()
        .map(|row| DatalibNode {
            source_id: Some("bridge".to_string()),
            ..row
        })
        .unwrap()
}

pub struct Bridge;

#[async_trait]
impl Source for Bridge {
    fn id(&self) -> &str {
        "bridge"
    }
    fn version(&self) -> u32 {
        1
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![&MESSAGES]
    }
    fn functions(&self) -> &'static [Function] {
        static FUNCTIONS: &[Function] = &[
            Function::new("message", Units::Rows(&MESSAGES)),
            Function::new("chat", Units::Values(&MESSAGES, "chat_id")),
        ];
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> Result<Output> {
        if name == "chat" {
            anyhow::ensure!(unit != "holodeck", "the safeties are off");
            return Ok(Output::nodes([NodeParts {
                document: Some(DocumentFacts::default()),
                ..NodeParts::of(row(unit, unit, ""))
            }]));
        }
        let Some(m) = read.get(&MESSAGES, unit).await? else {
            return Ok(Output::default());
        };
        let says = m.get("says").unwrap_or_default();
        let section = Section::says(Some(unit), datalib_etl_render::blocks::markdown(says));
        Ok(Output::nodes([NodeParts {
            section: Some(section.at(OrderKey::default().text(unit))),
            ..NodeParts::of(row(m.get("chat_id").unwrap_or_default(), unit, says))
        }]))
    }
}

/// Commit `statements` to the raw store at `path`, made if it is not there.
pub async fn commit(path: &Path, statements: &[&str]) -> String {
    let ddl = [
        "CREATE TABLE IF NOT EXISTS messages (\
         id TEXT PRIMARY KEY, chat_id TEXT NOT NULL, says TEXT)",
        "CREATE INDEX IF NOT EXISTS messages_by_chat ON messages (chat_id, id)",
    ];
    let writer = doltlite_raw::open(path, &ddl).await.unwrap();
    for sql in statements {
        let sql = Sql::dynamic(test_sql_id!(), *sql);
        sql.query().execute(&writer).await.unwrap();
    }
    doltlite_raw::commit_run(&writer, "change").await.unwrap();
    let head = doltlite_raw::head_commit(&writer).await.unwrap();
    writer.close().await;
    head.unwrap()
}

/// A run under `data_root`, from its `bridge/ingest`.
pub fn run_in(data_root: &Path) -> RenderSource {
    let raw = data_root.join("bridge/ingest");
    std::fs::create_dir_all(&raw).unwrap();
    RenderSource {
        name: "bridge".into(),
        provider: Provider::Test,
        rendered_root: data_root.join("bridge/render_markdown"),
        now: "2369-04-15T00:00:00+00:00".into(),
        cadence: Default::default(),
        limits: Default::default(),
        raw_db: doltlite_raw::db_path_for(&raw),
        progress: Default::default(),
    }
}
